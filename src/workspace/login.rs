use crate::private_journal::Disk;
use anyhow::{Context, Result};
use axum::http::{HeaderMap, HeaderValue, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    sync::Mutex,
    time::{Duration, Instant},
};

const COOKIE: &str = "__Host-messaging-workspace";
const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const MAX_SESSIONS: usize = 32;
const ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
type TokenDigest = [u8; 32];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredVerifier {
    salt: String,
    verifier: String,
}

pub(super) struct Login {
    salt: [u8; 16],
    verifier: [u8; 32],
    sessions: Mutex<BTreeMap<TokenDigest, Instant>>,
    next_try: tokio::sync::Mutex<Option<Instant>>,
}

pub(super) enum AttemptError {
    Invalid,
    SlowDown,
    Unavailable,
}

impl Login {
    pub(super) fn load(disk: &Disk) -> Result<Self> {
        let data = disk
            .read_private("workspace-password.json", 512)?
            .context("Missing workspace-password.json for browser login")?;
        let stored: StoredVerifier = serde_json::from_slice(&data)
            .ok()
            .context("Invalid workspace password verifier")?;
        Ok(Self {
            salt: decode(&stored.salt).context("Invalid workspace password salt")?,
            verifier: decode(&stored.verifier).context("Invalid workspace password verifier")?,
            sessions: Mutex::default(),
            next_try: tokio::sync::Mutex::default(),
        })
    }

    pub(super) async fn attempt(
        &self,
        owner_matches: bool,
        password: String,
        headers: &HeaderMap,
    ) -> std::result::Result<HeaderValue, AttemptError> {
        let mut next_try = self
            .next_try
            .try_lock()
            .map_err(|_| AttemptError::SlowDown)?;
        let now = Instant::now();
        if next_try.is_some_and(|until| now < until) {
            return Err(AttemptError::SlowDown);
        }
        *next_try = Some(now + Duration::from_secs(1));
        let (salt, verifier) = (self.salt, self.verifier);
        let verified = tokio::task::spawn_blocking(move || {
            pbkdf2::verify(
                pbkdf2::PBKDF2_HMAC_SHA256,
                ITERATIONS,
                &salt,
                password.as_bytes(),
                &verifier,
            )
            .is_ok()
        })
        .await
        .map_err(|_| AttemptError::Unavailable)?;
        if !owner_matches || !verified {
            return Err(AttemptError::Invalid);
        }
        let mut token = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut token)
            .map_err(|_| AttemptError::Unavailable)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| AttemptError::Unavailable)?;
        let now = Instant::now();
        sessions.retain(|_, until| *until > now);
        if let Some(old) = cookie_digest(headers) {
            sessions.remove(&old);
        }
        if sessions.len() >= MAX_SESSIONS
            && let Some((&oldest, _)) = sessions.iter().min_by_key(|(_, expiry)| *expiry)
        {
            sessions.remove(&oldest);
        }
        sessions.insert(token_digest(&token), now + LIFETIME);
        Ok(cookie(&URL_SAFE_NO_PAD.encode(token), LIFETIME.as_secs()))
    }

    pub(super) fn admitted(&self, headers: &HeaderMap) -> bool {
        let Some(key) = cookie_digest(headers) else {
            return false;
        };
        self.sessions.lock().is_ok_and(|sessions| {
            sessions
                .get(&key)
                .is_some_and(|until| *until > Instant::now())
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

fn decode<const N: usize>(value: &str) -> Option<[u8; N]> {
    let mut decoded = [0; N];
    (URL_SAFE_NO_PAD.decode_slice(value, &mut decoded).ok()? == N).then_some(decoded)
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
                if found.is_some() || value.len() != 43 {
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
