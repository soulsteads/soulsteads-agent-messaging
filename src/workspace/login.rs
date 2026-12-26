use super::owner::{self, Mode, Record};
use crate::private_journal::Disk;
use anyhow::{Context, Result, ensure};
use axum::http::{HeaderMap, HeaderValue, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const COOKIE: &str = "__Host-messaging-workspace";
const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const MAX_SESSIONS: usize = 32;
const OWNER_QUEUE: usize = 8;
const OWNER_WAIT: Duration = Duration::from_secs(5);
const ACCESS_KEY_PREFIX: &str = "swk_";
pub(super) const VERIFIER_FILE: &str = "workspace-access-key.sha256";
const VERIFIER_CONTEXT: &[u8] = b"soulsteads-messaging/workspace-access-key/v1";
const ENCODED_LEN: usize = 43;
pub(super) const VERIFIER_LIMIT: usize = ENCODED_LEN;
const MISSING_VERIFIER: &str = "Missing workspace access key; run workspace issue-key --directory <privateWorkspace.directory> while stopped";
type TokenDigest = [u8; 32];

pub(super) fn check_verifier_metadata(directory: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(directory.join(VERIFIER_FILE)) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => anyhow::bail!(MISSING_VERIFIER),
        Err(_) => anyhow::bail!("Cannot inspect workspace access-key verifier"),
    };
    // SAFETY: geteuid has no preconditions and does not change process state.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_file()
            && metadata.uid() == uid
            && metadata.mode() & 0o777 == 0o600
            && metadata.nlink() == 1
            && metadata.len() == ENCODED_LEN as u64,
        "Workspace access-key verifier must be an owner-only regular file; check workspace setup"
    );
    Ok(())
}

fn read_verifier(disk: &Disk) -> Result<Option<TokenDigest>> {
    disk.read_private(VERIFIER_FILE, ENCODED_LEN)?
        .map(|bytes| {
            std::str::from_utf8(&bytes)
                .ok()
                .and_then(decode)
                .context("Invalid workspace access-key verifier")
        })
        .transpose()
}

/// Issue a workspace-only credential from a trusted local operator command.
/// The journal directory lock excludes a running gateway or another issuer.
pub fn issue_access_key(directory: &Path, rotate: bool) -> Result<String> {
    super::validate_private_directory(directory)?;
    let disk = Disk::open(directory, VERIFIER_FILE, ENCODED_LEN)?;
    let prior = read_verifier(&disk)?;
    if rotate {
        ensure!(prior.is_some(), "No workspace access key to rotate");
    } else {
        ensure!(
            prior.is_none(),
            "Workspace access key already exists; use --rotate to replace it"
        );
    }
    let mut key = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| anyhow::anyhow!("Could not generate workspace access key"))?;
    let verifier = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), VERIFIER_CONTEXT);
    disk.write(
        URL_SAFE_NO_PAD.encode(verifier.as_ref()).as_bytes(),
        !rotate,
    )
    .context("Could not publish the workspace access-key verifier; inspect it before retrying")?;
    Ok(format!(
        "{ACCESS_KEY_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(key)
    ))
}

struct Session {
    expires: Instant,
    owner_authenticated: bool,
}

pub(super) struct Login {
    verifier: TokenDigest,
    sessions: Mutex<BTreeMap<TokenDigest, Session>>,
    tickets: Mutex<BTreeMap<TokenDigest, Instant>>,
    owner: Mutex<Result<Option<Record>, ()>>,
    owner_work: Arc<tokio::sync::Semaphore>,
    owner_waiting: tokio::sync::Semaphore,
}

pub(super) enum AttemptError {
    Invalid,
    Unavailable,
}

impl Login {
    pub(super) fn load(disk: &Disk) -> Result<Self> {
        Ok(Self {
            verifier: read_verifier(disk)?.context(MISSING_VERIFIER)?,
            sessions: Mutex::default(),
            tickets: Mutex::default(),
            owner: Mutex::new(Ok(owner::read(disk)?)),
            owner_work: Arc::new(tokio::sync::Semaphore::new(1)),
            owner_waiting: tokio::sync::Semaphore::new(OWNER_QUEUE),
        })
    }

    pub(super) fn attempt(
        &self,
        access_key: &str,
        headers: &HeaderMap,
    ) -> std::result::Result<HeaderValue, AttemptError> {
        self.verify_access_key(access_key)?;
        self.start_session(headers, false)
    }

    fn verify_access_key(&self, access_key: &str) -> std::result::Result<(), AttemptError> {
        let key = access_key
            .strip_prefix(ACCESS_KEY_PREFIX)
            .and_then(decode)
            .ok_or(AttemptError::Invalid)?;
        hmac::verify(
            &hmac::Key::new(hmac::HMAC_SHA256, &key),
            VERIFIER_CONTEXT,
            &self.verifier,
        )
        .map_err(|_| AttemptError::Invalid)
    }

    pub(super) fn issue_manager_ticket(
        &self,
        access_key: &str,
    ) -> std::result::Result<String, AttemptError> {
        self.verify_access_key(access_key)?;
        let mut token = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut token)
            .map_err(|_| AttemptError::Unavailable)?;
        let now = Instant::now();
        let mut tickets = self.tickets.lock().map_err(|_| AttemptError::Unavailable)?;
        tickets.retain(|_, deadline| *deadline > now);
        if tickets.len() >= 32 {
            return Err(AttemptError::Unavailable);
        }
        tickets.insert(token_digest(&token), now + Duration::from_secs(20));
        Ok(URL_SAFE_NO_PAD.encode(token))
    }

    pub(super) fn redeem_manager_ticket(
        &self,
        ticket: &str,
        headers: &HeaderMap,
    ) -> std::result::Result<HeaderValue, AttemptError> {
        let token = decode(ticket).ok_or(AttemptError::Invalid)?;
        let deadline = self
            .tickets
            .lock()
            .map_err(|_| AttemptError::Unavailable)?
            .remove(&token_digest(&token))
            .ok_or(AttemptError::Invalid)?;
        if deadline <= Instant::now() {
            return Err(AttemptError::Invalid);
        }
        self.start_session(headers, false)
    }

    pub(super) fn owner_mode(&self) -> Mode {
        self.owner
            .lock()
            .ok()
            .and_then(|state| {
                state
                    .as_ref()
                    .ok()
                    .map(|record| owner::mode(record.as_ref()))
            })
            .unwrap_or(Mode::Unavailable)
    }

    // Password hashing is intentionally bounded and moved off async workers.
    // Callers queue briefly for the single hashing slot instead of being
    // rejected by a global cooldown. A full queue is rejected immediately.
    pub(super) async fn owner_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        // Return queue capacity on grant, timeout, or cancellation of the waiter.
        let _waiting = self.owner_waiting.try_acquire().ok()?;
        tokio::time::timeout(OWNER_WAIT, self.owner_work.clone().acquire_owned())
            .await
            .ok()?
            .ok()
    }

    pub(super) fn prepare_owner(
        &self,
        code: &str,
        username: &str,
        password: &str,
    ) -> std::result::Result<(Record, Record), AttemptError> {
        let pending = self
            .owner
            .lock()
            .map_err(|_| AttemptError::Unavailable)?
            .as_ref()
            .map_err(|_| AttemptError::Unavailable)?
            .clone()
            .ok_or(AttemptError::Invalid)?;
        // The slow password derivation must not hold the conversation store
        // or block browser status reads while a new account is prepared.
        let account = owner::candidate(&pending, code, username, password)
            .map_err(|_| AttemptError::Unavailable)?
            .ok_or(AttemptError::Invalid)?;
        Ok((pending, account))
    }

    pub(super) fn commit_owner(
        &self,
        disk: &Disk,
        pending: Record,
        account: Record,
    ) -> std::result::Result<(), AttemptError> {
        let mut state = self.owner.lock().map_err(|_| AttemptError::Unavailable)?;
        let current = state.as_ref().map_err(|_| AttemptError::Unavailable)?;
        if current.as_ref() != Some(&pending) {
            return Err(AttemptError::Invalid);
        }
        // Expiry during the slow password derivation or the disk-lock wait is a
        // plain rejection; only a failed publication fails closed below.
        if !owner::enrollment_active(&pending) {
            return Err(AttemptError::Invalid);
        }
        if owner::commit_account(disk, &pending, &account).is_err() {
            // Fail closed after ambiguous publication; restart will validate
            // the durable private state rather than reopen enrollment.
            *state = Err(());
            return Err(AttemptError::Unavailable);
        }
        *state = Ok(Some(account));
        Ok(())
    }

    pub(super) fn attempt_password(
        &self,
        username: &str,
        password: &str,
        headers: &HeaderMap,
    ) -> std::result::Result<HeaderValue, AttemptError> {
        let record = self
            .owner
            .lock()
            .map_err(|_| AttemptError::Unavailable)?
            .as_ref()
            .map_err(|_| AttemptError::Unavailable)?
            .clone();
        if !owner::verify(record.as_ref(), username, password) {
            return Err(AttemptError::Invalid);
        }
        self.start_session(headers, true)
    }

    fn start_session(&self, headers: &HeaderMap, owner_authenticated: bool) -> std::result::Result<HeaderValue, AttemptError> {
        let mut token = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut token)
            .map_err(|_| AttemptError::Unavailable)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| AttemptError::Unavailable)?;
        let now = Instant::now();
        sessions.retain(|_, session| session.expires > now);
        if let Some(old) = cookie_digest(headers) {
            sessions.remove(&old);
        }
        if sessions.len() >= MAX_SESSIONS
            && let Some((&oldest, _)) = sessions.iter().min_by_key(|(_, session)| session.expires)
        {
            sessions.remove(&oldest);
        }
        sessions.insert(token_digest(&token), Session { expires: now + LIFETIME, owner_authenticated });
        Ok(cookie(&URL_SAFE_NO_PAD.encode(token), LIFETIME.as_secs()))
    }

    pub(super) fn admitted(&self, headers: &HeaderMap) -> bool {
        let Some(key) = cookie_digest(headers) else {
            return false;
        };
        self.sessions.lock().is_ok_and(|sessions| {
            sessions
                .get(&key)
                .is_some_and(|session| session.expires > Instant::now())
        })
    }

    // Legacy access keys and Manager tickets retain ordinary Workspace access,
    // but must never acquire new credential write or verification authority.
    pub(super) fn owner_admitted(&self, headers: &HeaderMap) -> bool {
        let Some(key) = cookie_digest(headers) else { return false; };
        self.sessions.lock().is_ok_and(|sessions| {
            sessions.get(&key).is_some_and(|session|
                session.owner_authenticated && session.expires > Instant::now())
        })
    }

    pub(super) fn revoke(&self, headers: &HeaderMap) -> HeaderValue {
        if let Some(key) = cookie_digest(headers)
            && let Ok(mut sessions) = self.sessions.lock()
        {
            sessions.remove(&key);
        }
        cookie("", 0)
    }
}

fn decode(value: &str) -> Option<[u8; 32]> {
    if value.len() != ENCODED_LEN {
        return None;
    }
    let mut decoded = [0; 32];
    (URL_SAFE_NO_PAD.decode_slice(value, &mut decoded).ok()? == decoded.len()).then_some(decoded)
}

fn token_digest(token: &[u8; 32]) -> TokenDigest {
    digest::digest(&digest::SHA256, token)
        .as_ref()
        .try_into()
        .unwrap()
}

fn cookie_digest(headers: &HeaderMap) -> Option<TokenDigest> {
    let mut found = None;
    for line in headers.get_all(header::COOKIE) {
        for pair in line.to_str().ok()?.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if name == COOKIE {
                if found.is_some() {
                    return None;
                }
                found = Some(token_digest(&decode(value)?));
            }
        }
    }
    found
}

fn cookie(value: &str, max_age: u64) -> HeaderValue {
    let mut value = HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Strict"
    ))
    .unwrap();
    value.set_sensitive(true);
    value
}

#[cfg(test)]
mod manager_tests {
    use super::*;

    #[tokio::test]
    async fn owner_attempts_queue_instead_of_being_locked_out() {
        let login = Arc::new(Login {
            verifier: [0; 32],
            owner: Mutex::new(Ok(None)),
            owner_work: Arc::new(tokio::sync::Semaphore::new(1)),
            owner_waiting: tokio::sync::Semaphore::new(OWNER_QUEUE),
            sessions: Mutex::default(),
            tickets: Mutex::default(),
        });
        let held = login.owner_slot().await.unwrap();
        let waiters: Vec<_> = (0..OWNER_QUEUE)
            .map(|_| {
                let login = login.clone();
                tokio::spawn(async move { login.owner_slot().await.is_some() })
            })
            .collect();
        tokio::task::yield_now().await;
        // The queue is full: an extra caller is turned away immediately.
        assert!(login.owner_slot().await.is_none());
        drop(held);
        for waiter in waiters {
            assert!(waiter.await.unwrap());
        }
        assert!(login.owner_slot().await.is_some());
    }

    #[tokio::test]
    async fn cancelled_owner_waiter_releases_queue_capacity() {
        use std::task::Poll;

        let login = Login {
            verifier: [0; 32],
            owner: Mutex::new(Ok(None)),
            owner_work: Arc::new(tokio::sync::Semaphore::new(1)),
            owner_waiting: tokio::sync::Semaphore::new(OWNER_QUEUE),
            sessions: Mutex::default(),
            tickets: Mutex::default(),
        };
        let held = login.owner_slot().await.unwrap();
        let mut waiters = Vec::new();
        for _ in 0..OWNER_QUEUE {
            let mut waiter = Box::pin(login.owner_slot());
            assert!(matches!(futures::poll!(&mut waiter), Poll::Pending));
            waiters.push(waiter);
        }
        assert!(login.owner_slot().await.is_none());

        drop(waiters.pop().unwrap());
        let mut replacement = Box::pin(login.owner_slot());
        assert!(matches!(futures::poll!(&mut replacement), Poll::Pending));
        drop(held);
        for waiter in waiters {
            assert!(waiter.await.is_some());
        }
        assert!(replacement.await.is_some());
    }

    #[test]
    fn manager_ticket_is_expiring_single_use_and_native_session() {
        let bytes = [7_u8; 32];
        let key = format!("swk_{}", URL_SAFE_NO_PAD.encode(bytes));
        let verifier = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &bytes), VERIFIER_CONTEXT)
            .as_ref()
            .try_into()
            .unwrap();
        let login = Login {
            verifier,
            owner: Mutex::new(Ok(None)),
            owner_work: Arc::new(tokio::sync::Semaphore::new(1)),
            owner_waiting: tokio::sync::Semaphore::new(OWNER_QUEUE),
            sessions: Mutex::default(),
            tickets: Mutex::default(),
        };
        let headers = HeaderMap::new();
        assert!(matches!(
            login.issue_manager_ticket("bad"),
            Err(AttemptError::Invalid)
        ));
        let ticket = login.issue_manager_ticket(&key).ok().unwrap();
        assert_eq!(ticket.len(), 43);
        let cookie = login.redeem_manager_ticket(&ticket, &headers).ok().unwrap();
        let cookie = cookie.to_str().unwrap();
        assert!(cookie.contains("Secure; HttpOnly; SameSite=Strict"));
        let mut browser = HeaderMap::new();
        browser.insert(
            header::COOKIE,
            HeaderValue::from_str(cookie.split(';').next().unwrap()).unwrap(),
        );
        assert!(login.admitted(&browser));
        assert!(!login.owner_admitted(&browser));
        assert!(matches!(
            login.redeem_manager_ticket(&ticket, &headers),
            Err(AttemptError::Invalid)
        ));
        let expired = login.issue_manager_ticket(&key).ok().unwrap();
        login
            .tickets
            .lock()
            .unwrap()
            .insert(token_digest(&decode(&expired).unwrap()), Instant::now());
        assert!(matches!(
            login.redeem_manager_ticket(&expired, &headers),
            Err(AttemptError::Invalid)
        ));
        let _ = login.revoke(&browser);
        assert!(!login.admitted(&browser));
    }
}
