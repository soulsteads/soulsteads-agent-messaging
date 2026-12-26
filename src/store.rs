use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub connector: String,
    pub thread_id: String,
    pub session_id: String,
    pub cwd: String,
    pub backend_id: String,
    pub updated_at: String,
    #[serde(default = "default_backend")]
    pub backend: String,
}

fn default_backend() -> String {
    "opencode".into()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    connector: String,
    thread_id: String,
    backend: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    version: u8,
    sessions: Vec<Entry>,
    #[serde(default)]
    selected_backends: Vec<Selection>,
}

const MAX_STORE_BYTES: usize = 16 * 1024 * 1024;

pub struct WorkingDirectoryAudit {
    pub checked: usize,
    /// Zero-based positions in the persisted sessions array; no sensitive fields.
    pub issues: Vec<(usize, &'static str)>,
}

fn working_directory_issue(path: &Path) -> Option<&'static str> {
    if !path.is_absolute() {
        return Some("path is not absolute");
    }
    match fs::metadata(path) {
        Ok(metadata) if !metadata.is_dir() => return Some("path is not a directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some("directory is missing");
        }
        Err(_) => return Some("directory cannot be accessed"),
        Ok(_) => {}
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return Some("invalid directory path");
        };
        // SAFETY: path is a valid nul-terminated C string for the duration of the call.
        if unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) }
            != 0
        {
            return Some("directory cannot be accessed");
        }
    }
    match path.canonicalize() {
        Ok(real) if real.as_os_str() == path.as_os_str() => None,
        Ok(_) => Some("resolved path differs from the saved path"),
        Err(_) => Some("directory cannot be resolved"),
    }
}

pub struct Store(
    pub PathBuf,
    #[cfg(unix)] Option<std::sync::Mutex<crate::private_journal::Disk>>,
);
impl Store {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self(
            path.as_ref().to_owned(),
            #[cfg(unix)]
            None,
        )
    }

    #[cfg(unix)]
    pub(crate) fn bind_workspace_directory(&mut self, state: &Path) -> Result<()> {
        anyhow::ensure!(
            self.0 == state.join("sessions.json"),
            "Unexpected workspace session store"
        );
        crate::workspace::validate_private_directory(state)?;
        let disk = crate::private_journal::Disk::open(state, "sessions.json", MAX_STORE_BYTES)?;
        Self::read_private(&disk)?;
        self.1 = Some(std::sync::Mutex::new(disk));
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn check_workspace_directory(&self) -> Result<()> {
        let disk = self
            .1
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Workspace session store is not bound"))?;
        let disk = disk
            .lock()
            .map_err(|_| anyhow::anyhow!("Workspace session store lock failed"))?;
        Self::read_private(&disk).map(|_| ())
    }

    fn empty() -> Document {
        Document {
            version: 2,
            sessions: vec![],
            selected_backends: vec![],
        }
    }

    #[cfg(unix)]
    fn read_private(disk: &crate::private_journal::Disk) -> Result<(Document, bool)> {
        disk.confirm_pending_publication()?;
        match disk.read()? {
            Some(data) => Ok((Self::decode(&data)?, false)),
            None => Ok((Self::empty(), true)),
        }
    }

    fn read(&self) -> Result<Document> {
        #[cfg(unix)]
        if let Some(disk) = &self.1 {
            let disk = disk
                .lock()
                .map_err(|_| anyhow::anyhow!("Workspace session store lock failed"))?;
            return Ok(Self::read_private(&disk)?.0);
        }
        reject_symlinks(&self.0)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = match options.open(&self.0) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::empty());
            }
            Err(error) => return Err(error.into()),
        };
        let mut data = Vec::new();
        file.take(MAX_STORE_BYTES as u64 + 1)
            .read_to_end(&mut data)?;
        if data.len() > MAX_STORE_BYTES {
            bail!("session store exceeds size limit");
        }
        Self::decode(&data)
    }

    pub(crate) fn check_readable(&self) -> Result<()> {
        self.read().map(|_| ())
    }

    fn decode(data: &[u8]) -> Result<Document> {
        let parsed: serde_json::Value = serde_json::from_slice(data)?;
        if parsed["version"] == 2 && !parsed["selectedBackends"].is_array() {
            bail!("invalid backend selections");
        }
        let mut document: Document = serde_json::from_value(parsed)?;
        if ![1, 2].contains(&document.version) {
            bail!("invalid session store version");
        }
        if document.version == 1 {
            document.selected_backends.clear();
        }
        for entry in &mut document.sessions {
            if entry.backend.is_empty() {
                entry.backend = default_backend();
            }
        }
        document.version = 2;
        Ok(document)
    }
    /// Inspect a stopped Private Workspace store using its normal owner-only
    /// admission and reader. No files are created or rewritten.
    pub fn audit_private_working_directories(self) -> Result<WorkingDirectoryAudit> {
        #[cfg(unix)]
        {
            let mut store = self;
            let state = store
                .0
                .parent()
                .ok_or_else(|| anyhow::anyhow!("Invalid workspace session store"))?
                .to_owned();
            store.bind_workspace_directory(&state)?;
            Ok(Self::audit_document(store.read()?))
        }
        #[cfg(not(unix))]
        bail!("Private Workspace audit requires Unix")
    }

    /// Inspect saved paths without mutating the store or contacting an adapter.
    pub fn audit_working_directories(&self) -> Result<WorkingDirectoryAudit> {
        match fs::symlink_metadata(&self.0) {
            Ok(metadata) if !metadata.is_file() => bail!("session store is not a regular file"),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(Self::audit_document(self.read()?))
    }

    fn audit_document(data: Document) -> WorkingDirectoryAudit {
        WorkingDirectoryAudit {
            checked: data.sessions.len(),
            issues: data
                .sessions
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| {
                    working_directory_issue(Path::new(&entry.cwd)).map(|issue| (index, issue))
                })
                .collect(),
        }
    }

    pub fn get(&self, connector: &str, thread: &str, backend: &str) -> Result<Option<Entry>> {
        Ok(self.read()?.sessions.into_iter().find(|entry| {
            entry.connector == connector && entry.thread_id == thread && entry.backend == backend
        }))
    }

    #[cfg(unix)]
    pub(crate) fn workspace_recovery_entry(
        &self,
        thread: &str,
        fallback: &str,
    ) -> Result<Option<Entry>> {
        let disk = self.1.as_ref().ok_or_else(|| anyhow::anyhow!("Workspace session store is not bound"))?;
        let disk = disk.lock().map_err(|_| anyhow::anyhow!("Workspace session store lock failed"))?;
        if disk.has_pending_publication() {
            return Ok(None);
        }
        let Some(data) = disk.read()? else { return Ok(None); };
        let document = Self::decode(&data)?;
        let mut selections = document.selected_backends.iter().filter(|row| {
            row.connector == "workspace" && row.thread_id == thread
        });
        let selected = selections.next().map_or(fallback, |row| row.backend.as_str());
        if selected != "soulsteads" || selections.next().is_some() {
            return Ok(None);
        }
        let mut entries = document.sessions.iter().filter(|row| {
            row.connector == "workspace" && row.thread_id == thread
        });
        let Some(entry) = entries.next() else { return Ok(None); };
        if entry.backend != selected || entries.next().is_some()
            || document.sessions.iter().any(|row| {
                !std::ptr::eq(row, entry) && row.session_id == entry.session_id
            })
        {
            return Ok(None);
        }
        Ok(Some(entry.clone()))
    }
    pub fn selected(&self, connector: &str, thread: &str, fallback: &str) -> Result<String> {
        let data = self.read()?;
        if let Some(entry) = data
            .selected_backends
            .iter()
            .find(|entry| entry.connector == connector && entry.thread_id == thread)
        {
            return Ok(entry.backend.clone());
        }
        if data.sessions.iter().any(|entry| {
            entry.connector == connector && entry.thread_id == thread && entry.backend == "opencode"
        }) {
            return Ok(default_backend());
        }
        Ok(fallback.into())
    }

    #[cfg(unix)]
    pub(crate) fn legacy_home_entries(&self, thread: &str) -> Result<(Vec<String>, Vec<Entry>)> {
        let data = self.read()?;
        let selections = data.selected_backends.into_iter().filter(|entry| {
            entry.connector == "workspace" && entry.thread_id == thread
        }).map(|entry| entry.backend).collect();
        let entries = data.sessions.into_iter().filter(|entry| {
            entry.connector == "workspace" && entry.thread_id == thread
                && entry.backend == crate::home_link::LINKED
        }).collect();
        Ok((selections, entries))
    }
    pub fn set(&self, entry: Entry, select: bool) -> Result<()> {
        self.update(|data| {
            data.sessions.retain(|old| {
                !(old.connector == entry.connector
                    && old.thread_id == entry.thread_id
                    && old.backend == entry.backend)
            });
            if select {
                Self::select(data, &entry.connector, &entry.thread_id, &entry.backend);
            }
            data.sessions.push(entry);
        })
    }
    /// A fresh context handoff may never displace a saved target binding.
    /// Check under the same store writer lock used by ordinary updates.
    pub(crate) fn set_new(&self, entry: Entry) -> Result<()> {
        self.update_checked(|data| {
            if data.sessions.iter().any(|old| {
                old.connector == entry.connector
                    && old.thread_id == entry.thread_id
                    && old.backend == entry.backend
            }) {
                bail!("Target session binding already exists");
            }
            Self::select(data, &entry.connector, &entry.thread_id, &entry.backend);
            data.sessions.push(entry);
            Ok(())
        })
    }
    pub fn set_selected(&self, connector: &str, thread: &str, backend: &str) -> Result<()> {
        self.update(|data| Self::select(data, connector, thread, backend))
    }
    fn select(data: &mut Document, connector: &str, thread: &str, backend: &str) {
        data.selected_backends
            .retain(|old| old.connector != connector || old.thread_id != thread);
        data.selected_backends.push(Selection {
            connector: connector.into(),
            thread_id: thread.into(),
            backend: backend.into(),
        });
    }
    pub fn remove(&self, connector: &str, thread: &str, backend: Option<&str>) -> Result<()> {
        self.update(|data| {
            data.sessions.retain(|entry| {
                entry.connector != connector
                    || entry.thread_id != thread
                    || backend.is_some_and(|name| name != entry.backend)
            });
            if backend.is_none() {
                data.selected_backends
                    .retain(|entry| entry.connector != connector || entry.thread_id != thread);
            }
        })
    }
    fn update(&self, action: impl FnOnce(&mut Document)) -> Result<()> {
        self.update_checked(|data| { action(data); Ok(()) })
    }

    fn update_checked(&self, action: impl FnOnce(&mut Document) -> Result<()>) -> Result<()> {
        #[cfg(unix)]
        if let Some(disk) = &self.1 {
            let disk = disk
                .lock()
                .map_err(|_| anyhow::anyhow!("Workspace session store lock failed"))?;
            let (mut document, missing) = Self::read_private(&disk)?;
            action(&mut document)?;
            return disk.write(&serde_json::to_vec_pretty(&document)?, missing);
        }
        let parent = self
            .0
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        reject_symlinks(&self.0)?;
        fs::create_dir_all(parent)?;
        let lock_path = self.0.with_file_name(format!(
            "{}.lock",
            self.0.file_name().unwrap_or_default().to_string_lossy()
        ));
        let mut lock = None;
        for _ in 0..200 {
            reject_symlinks(&lock_path)?;
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            match options.open(&lock_path) {
                Ok(file) => {
                    lock = Some(file);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(metadata) = fs::symlink_metadata(&lock_path) {
                        if metadata.file_type().is_symlink() {
                            bail!("Symlink lock rejected");
                        }
                        if metadata.modified().is_ok_and(|time| {
                            SystemTime::now()
                                .duration_since(time)
                                .is_ok_and(|age| age > Duration::from_secs(30))
                        }) {
                            let _ = fs::remove_file(&lock_path);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error.into()),
            }
        }
        let Some(lock) = lock else {
            bail!("timed out locking session store");
        };
        struct LockGuard {
            file: fs::File,
            path: PathBuf,
        }
        impl Drop for LockGuard {
            fn drop(&mut self) {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if let (Ok(owned), Ok(current)) =
                        (self.file.metadata(), fs::symlink_metadata(&self.path))
                        && owned.ino() == current.ino()
                        && owned.dev() == current.dev()
                    {
                        let _ = fs::remove_file(&self.path);
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
        let _lock = LockGuard {
            file: lock,
            path: lock_path,
        };
        let mut document = self.read()?;
        action(&mut document)?;
        let temporary = parent.join(format!(".sessions-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&serde_json::to_vec_pretty(&document)?)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&temporary, &self.0)?;
            fs::File::open(parent)?.sync_all().map_err(|error| {
                anyhow::anyhow!(
                    "Session store published; directory durability sync failed: {error}"
                )
            })?;
            Ok(())
        })();
        if temporary.exists() {
            let _ = fs::remove_file(temporary);
        }
        result
    }
}

pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    reject_symlinks(path)?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".private-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if temporary.exists() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn reject_symlinks(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("Symlink in session store path rejected")
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
