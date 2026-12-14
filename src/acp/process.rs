//! Owned ACP subprocess lifecycle and shutdown.

use super::Client;
#[cfg(test)]
use anyhow::bail;
use anyhow::{Context, Result};
#[cfg(test)]
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::process::Child;

pub(super) fn terminate_owned_group(child: &mut Child) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        // Tokio only clears Child::id after wait/try_wait has reaped it. Do not
        // use a numeric group once that ownership proof has gone away.
        let pid = child.id().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "owned ACP process identity is no longer available",
            )
        })?;
        if unsafe { libc::kill(-(pid as i32), libc::SIGKILL) } == -1 {
            let error = std::io::Error::last_os_error();
            #[cfg(target_os = "macos")]
            if error.raw_os_error() == Some(libc::EPERM)
                && owned_child_exited_without_reaping(child)?
            {
                // Darwin refuses to signal a group whose only member is the
                // unreaped leader. Keep the leader pinned while checking.
                let mut members = [0u32; 2];
                let count = unsafe {
                    libc::proc_listpgrppids(
                        pid as i32,
                        members.as_mut_ptr().cast(),
                        size_of_val(&members) as libc::c_int,
                    )
                };
                if count == 1 && members[0] == pid {
                    return Ok(());
                }
            }
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    child.start_kill()
}
// Claude's native process shutdown itself waits up to five seconds. Leave it a
// small outer margin so its cooperative reap completes before this fallback.
const OWNED_PROCESS_SHUTDOWN_GRACE: Duration = Duration::from_secs(6);
const OWNED_PROCESS_POST_FORCE_REAP: Duration = Duration::from_secs(1);
#[cfg(unix)]
const OWNED_PROCESS_EXIT_POLL: Duration = Duration::from_millis(5);

#[cfg(unix)]
fn owned_child_exited_without_reaping(child: &Child) -> std::io::Result<bool> {
    let pid = child.id().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "owned ACP process identity is no longer available",
        )
    })?;
    // WNOWAIT preserves the leader PID/PGID until the forced group cleanup has
    // either happened or failed. Tokio's wait is cancellation-safe, but it
    // reaps a completed child when polled, which would lose that ownership.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } == -1
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.si_signo != 0)
}

#[cfg(unix)]
async fn wait_for_owned_child_exit_without_reaping(child: &Child) -> std::io::Result<()> {
    loop {
        if owned_child_exited_without_reaping(child)? {
            return Ok(());
        }
        tokio::time::sleep(OWNED_PROCESS_EXIT_POLL).await;
    }
}

impl Client {
    pub async fn shutdown(&self) -> Result<()> {
        #[cfg(test)]
        if self.inner.shutdown_failure.swap(false, Ordering::SeqCst) {
            bail!("Synthetic owned ACP shutdown failure");
        }
        let mut child = self.inner.child.lock().await;
        if child.id().is_none() {
            child.wait().await?;
            self.inner.close("ACP process closed").await;
            self.inner.state.lock().await.session = None;
            return Ok(());
        }
        // Mark the client closed before grace begins so a new prompt cannot
        // race shutdown. The connection driver observes this flag and leaves
        // cooperative EOF/reap to this serialized owner path.
        self.inner.close("ACP process closed").await;
        let stdin_closed =
            match tokio::time::timeout(OWNED_PROCESS_SHUTDOWN_GRACE, self.inner.stdin.lock()).await
            {
                Ok(mut stdin) => {
                    drop(stdin.take());
                    true
                }
                Err(_) => false,
            };
        #[cfg(unix)]
        if stdin_closed {
            // Do not call Tokio's wait during the grace period: it reaps an
            // early-exiting group leader before its still-running descendants
            // can be signalled. WNOWAIT observes EOF shutdown without giving
            // up the owned PID/PGID.
            match tokio::time::timeout(
                OWNED_PROCESS_SHUTDOWN_GRACE,
                wait_for_owned_child_exit_without_reaping(&child),
            )
            .await
            {
                Ok(Ok(())) | Err(_) => {}
                Ok(Err(error)) => {
                    self.inner.close("ACP process closed").await;
                    return Err(error)
                        .context("checking owned ACP process identity before shutdown");
                }
            }
        }
        #[cfg(not(unix))]
        if stdin_closed {
            match tokio::time::timeout(OWNED_PROCESS_SHUTDOWN_GRACE, child.wait()).await {
                Ok(Ok(_)) => {
                    self.inner.state.lock().await.session = None;
                    return Ok(());
                }
                Ok(Err(error)) => return Err(error).context("reaping owned ACP process"),
                Err(_) => {}
            }
        }
        terminate_owned_group(&mut child).context("forcing owned ACP process group shutdown")?;
        let reaped = match tokio::time::timeout(OWNED_PROCESS_POST_FORCE_REAP, child.wait()).await {
            Ok(status) => status.context("reaping forced owned ACP process"),
            Err(_) => Err(anyhow::anyhow!(
                "owned ACP process did not reap after forced shutdown"
            )),
        };
        reaped?;
        self.inner.state.lock().await.session = None;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn fail_expiry_shutdown_once(&self) {
        self.inner.shutdown_failure.store(true, Ordering::SeqCst);
    }
    #[cfg(test)]
    pub(crate) async fn hold_expiry_shutdown(&self) -> tokio::sync::MutexGuard<'_, Child> {
        self.inner.child.lock().await
    }
    #[cfg(test)]
    pub(crate) fn same_expiry_client(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}
