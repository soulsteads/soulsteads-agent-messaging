//! Owner-only, atomically replaced JSON journal storage.

use anyhow::{Context, Result, ensure};
use std::path::Path;

pub(crate) use platform::Disk;

#[cfg(unix)]
mod platform {
    use super::*;
    use std::{
        ffi::CString,
        fs::{self, File, OpenOptions},
        io::{Read, Write},
        os::fd::{AsRawFd, FromRawFd},
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        path::PathBuf,
        sync::atomic::{AtomicBool, Ordering},
    };

    pub(crate) struct Disk {
        path: PathBuf,
        directory: File,
        filename: String,
        limit: usize,
        pending_publication: AtomicBool,
        #[cfg(test)]
        fail_directory_sync: AtomicBool,
    }
    impl Disk {
        pub(crate) fn open(path: &Path, filename: impl Into<String>, limit: usize) -> Result<Self> {
            let disk = Self::open_bound(path, filename, limit)?;
            disk.directory
                .try_lock()
                .context("Journal directory is already in use")?;
            disk.rebind()?;
            Ok(disk)
        }

        /// Read one admitted owner-only snapshot without acquiring the writer
        /// lock. Never returns a writable journal handle to the caller.
        pub(crate) fn read_snapshot(path: &Path, filename: &str, limit: usize) -> Result<Option<Vec<u8>>> {
            Self::open_bound(path, filename, limit)?.read()
        }

        fn open_bound(path: &Path, filename: impl Into<String>, limit: usize) -> Result<Self> {
            let directory = Self::open_directory(path)?;
            let disk = Self {
                path: path.into(),
                directory,
                filename: filename.into(),
                limit,
                pending_publication: AtomicBool::new(false),
                #[cfg(test)]
                fail_directory_sync: AtomicBool::new(false),
            };
            disk.rebind()?;
            Ok(disk)
        }

        /// Check directory admission without taking a lock or opening the journal.
        pub(crate) fn validate_directory(path: &Path) -> Result<()> {
            let directory = Self::open_directory(path)?;
            Self::check_binding(path, &directory)
        }

        fn open_directory(path: &Path) -> Result<File> {
            ensure!(
                path.is_absolute() && path != Path::new("/") && path.canonicalize()? == path,
                "Journal directory must be an existing absolute, non-symlink directory"
            );
            let directory = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)?;
            let metadata = directory.metadata()?;
            // SAFETY: geteuid has no preconditions and does not change process state.
            ensure!(
                metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o777 == 0o700,
                "Journal directory must be owned by the bridge and have mode 0700"
            );
            Ok(directory)
        }

        pub(crate) fn rebind(&self) -> Result<()> {
            Self::check_binding(&self.path, &self.directory)
        }

        fn check_binding(path: &Path, directory: &File) -> Result<()> {
            ensure!(path.canonicalize()? == path, "Journal directory changed");
            let named = fs::symlink_metadata(path)?;
            let opened = directory.metadata()?;
            ensure!(
                named.is_dir()
                    && named.dev() == opened.dev()
                    && named.ino() == opened.ino()
                    && named.uid() == unsafe { libc::geteuid() }
                    && named.mode() & 0o777 == 0o700,
                "Journal directory changed"
            );
            Ok(())
        }

        pub(crate) fn read(&self) -> Result<Option<Vec<u8>>> {
            self.read_private(&self.filename, self.limit)
        }

        pub(crate) fn read_private(&self, filename: &str, limit: usize) -> Result<Option<Vec<u8>>> {
            self.read_bounded(filename, limit, false)
        }

        pub(crate) fn read_prefix(&self, limit: usize) -> Result<Option<Vec<u8>>> {
            self.read_bounded(&self.filename, limit, true)
        }

        fn read_bounded(
            &self,
            filename: &str,
            limit: usize,
            prefix: bool,
        ) -> Result<Option<Vec<u8>>> {
            self.rebind()?;
            let path = self.path.join(filename);
            let name = CString::new(filename)?;
            ensure!(
                !filename.is_empty() && !filename.contains('/') && !matches!(filename, "." | ".."),
                "Invalid private filename"
            );
            // SAFETY: the directory and NUL-terminated name remain live for openat.
            let fd = unsafe {
                libc::openat(
                    self.directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::NotFound {
                    self.rebind()?;
                    return Ok(None);
                }
                return Err(error.into());
            }
            // SAFETY: openat returned a new descriptor, transferred to this File.
            let file = unsafe { File::from_raw_fd(fd) };
            let before = file.metadata()?;
            ensure!(
                before.is_file()
                    && before.nlink() == 1
                    && before.mode() & 0o777 == 0o600
                    && before.uid() == self.directory.metadata()?.uid()
                    && (prefix || before.len() <= limit as u64),
                "Unsafe or oversized journal"
            );
            let mut bytes = Vec::new();
            let read_limit = limit as u64 + u64::from(!prefix);
            (&file).take(read_limit).read_to_end(&mut bytes)?;
            let identity = |m: fs::Metadata| {
                (
                    m.dev(),
                    m.ino(),
                    m.nlink(),
                    m.mode(),
                    m.uid(),
                    m.len(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                )
            };
            ensure!(
                bytes.len() as u64 == before.len().min(read_limit)
                    && identity(before.clone()) == identity(file.metadata()?)
                    && identity(before) == identity(fs::symlink_metadata(path)?),
                "journal changed during read"
            );
            self.rebind()?;
            Ok(Some(bytes))
        }

        pub(crate) fn write(&self, bytes: &[u8], initialize: bool) -> Result<()> {
            self.write_private(&self.filename, bytes, initialize)
        }

        pub(crate) fn write_private(
            &self,
            filename: &str,
            bytes: &[u8],
            initialize: bool,
        ) -> Result<()> {
            ensure!(bytes.len() <= self.limit, "Private journal is too large");
            self.rebind()?;
            let mut tmp = tempfile::NamedTempFile::new_in(&self.path)?;
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
            tmp.write_all(bytes)?;
            self.publish_private(filename, tmp, initialize)
        }

        pub(crate) fn publish_private(
            &self,
            filename: &str,
            tmp: tempfile::NamedTempFile,
            initialize: bool,
        ) -> Result<()> {
            ensure!(
                !filename.is_empty() && !filename.contains('/') && !matches!(filename, "." | ".."),
                "Invalid private filename"
            );
            let staged = tmp.as_file().metadata()?;
            let named = fs::symlink_metadata(tmp.path())?;
            ensure!(
                tmp.path().parent() == Some(self.path.as_path())
                    && staged.is_file()
                    && staged.mode() & 0o777 == 0o600
                    && staged.nlink() == 1
                    && staged.uid() == self.directory.metadata()?.uid()
                    && (staged.dev(), staged.ino()) == (named.dev(), named.ino()),
                "Unsafe private publication"
            );
            tmp.as_file().sync_all()?;
            self.rebind()?;
            let path = self.path.join(filename);
            let file = if initialize {
                tmp.persist_noclobber(&path)
            } else {
                tmp.persist(&path)
            }
            .map_err(|e| e.error)?;
            self.pending_publication.store(true, Ordering::Relaxed);
            self.sync_directory()?;
            let named = fs::symlink_metadata(path)?;
            let opened = file.metadata()?;
            ensure!(
                named.is_file()
                    && named.nlink() == 1
                    && named.dev() == opened.dev()
                    && named.ino() == opened.ino()
                    && named.len() == staged.len(),
                "Journal publication changed"
            );
            self.pending_publication.store(false, Ordering::Relaxed);
            Ok(())
        }

        #[cfg(test)]
        pub(crate) fn fail_next_directory_sync(&self) {
            self.fail_directory_sync.store(true, Ordering::SeqCst);
        }

        /// Called under the same transaction lock as read/write. A visible
        /// rename is not durable until the parent directory has been synced.
        pub(crate) fn confirm_pending_publication(&self) -> Result<()> {
            if self.pending_publication.load(Ordering::Relaxed) {
                self.sync_directory()?;
                self.pending_publication.store(false, Ordering::Relaxed);
            }
            Ok(())
        }

        pub(crate) fn has_pending_publication(&self) -> bool {
            self.pending_publication.load(Ordering::Relaxed)
        }

        pub(crate) fn sync_directory(&self) -> Result<()> {
            self.rebind()?;
            #[cfg(test)]
            if self.fail_directory_sync.swap(false, Ordering::SeqCst) {
                anyhow::bail!("Synthetic failure before directory sync");
            }
            self.directory.sync_all()?;
            self.rebind()
        }
    }
}

#[cfg(not(unix))]
mod platform {
    use super::*;
    pub(crate) struct Disk;
    impl Disk {
        pub(crate) fn open(_: &Path, _: &'static str, _: usize) -> Result<Self> {
            anyhow::bail!("Private journals require Unix")
        }
        pub(crate) fn validate_directory(_: &Path) -> Result<()> {
            anyhow::bail!("Private journals require Unix")
        }
        pub(crate) fn read(&self) -> Result<Option<Vec<u8>>> {
            unreachable!()
        }
        pub(crate) fn write(&self, _: &[u8], _: bool) -> Result<()> {
            unreachable!()
        }
    }
}
