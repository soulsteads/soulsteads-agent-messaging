//! Explicitly enrolled browser-owner credentials. The existing Workspace
//! access key is independent and retained for trusted local integrations.
use crate::private_journal::Disk;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    hmac, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::{
    num::NonZeroU32,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const FILE: &str = "workspace-owner.json";
const LIMIT: usize = 4096;
const TTL: u64 = 30 * 60;
const ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Legacy,
    Enrollment,
    Account,
    Unavailable,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Record {
    Enrollment {
        verifier: [u8; 32],
        issued_at: u64,
        expires_at: u64,
    },
    Account {
        username: String,
        kdf_version: u32,
        salt: [u8; 16],
        verifier: [u8; 32],
    },
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Could not generate private owner material"))?;
    Ok(bytes)
}

fn code_digest(code: &str) -> [u8; 32] {
    hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, code.as_bytes()),
        b"soulsteads-messaging/owner-enrollment/v1",
    )
    .as_ref()
    .try_into()
    .unwrap()
}

fn valid_username(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn valid_password(password: &str) -> bool {
    (15..=512).contains(&password.len()) && password.chars().count() >= 15
}

pub(super) fn read(disk: &Disk) -> Result<Option<Record>> {
    let Some(bytes) = disk.read_private(FILE, LIMIT)? else {
        return Ok(None);
    };
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Invalid private owner state"))?;
    ensure!(
        match &record {
            Record::Enrollment {
                issued_at,
                expires_at,
                ..
            } => expires_at.checked_sub(*issued_at) == Some(TTL),
            Record::Account {
                username,
                kdf_version,
                ..
            } => valid_username(username) && *kdf_version == 1,
        },
        "Invalid private owner state"
    );
    Ok(Some(record))
}

fn publish(disk: &Disk, previous: Option<&Record>, next: &Record) -> Result<()> {
    // The private directory remains locked by the same gateway/CLI. A host
    // state change must be reviewed rather than silently overwritten.
    ensure!(
        read(disk)?.as_ref() == previous,
        "Private owner state changed"
    );
    let data = serde_json::to_vec(next)?;
    let write = disk.write_private(FILE, &data, previous.is_none());
    // A failed directory sync can follow a visible rename. Do not report
    // success without durable publication and exact readback.
    disk.confirm_pending_publication()?;
    if read(disk)?.as_ref() == Some(next) {
        return Ok(());
    }
    write.context("Could not publish private owner state")?;
    anyhow::bail!("Private owner publication could not be confirmed")
}

/// A host-local stopped-workspace operation; no HTTP code issuance exists.
/// The established directory lock excludes running gateways and issuers.
pub fn issue_enrollment(directory: &Path) -> Result<String> {
    issue_enrollment_with(directory, true)
}

/// Only the exclusive first-run setup may call this. Unlike the explicit
/// host command, automatic setup never replaces a pending enrollment.
pub(super) fn issue_first_enrollment(directory: &Path) -> Result<String> {
    issue_enrollment_with(directory, false)
}

fn issue_enrollment_with(directory: &Path, replace_pending: bool) -> Result<String> {
    super::validate_private_directory(directory)?;
    super::login::check_verifier_metadata(directory)?;
    let disk = Disk::open(directory, FILE, LIMIT)?;
    let prior = read(&disk)?;
    ensure!(
        !matches!(prior, Some(Record::Account { .. })),
        "Owner account already exists"
    );
    ensure!(
        replace_pending || prior.is_none(),
        "Owner enrollment already exists; use the saved setup or explicitly issue a replacement while stopped"
    );
    let code = format!("swe_{}", URL_SAFE_NO_PAD.encode(random::<32>()?));
    let issued_at = now()?;
    let expires_at = issued_at
        .checked_add(TTL)
        .context("Invalid enrollment clock")?;
    publish(
        &disk,
        prior.as_ref(),
        &Record::Enrollment {
            verifier: code_digest(&code),
            issued_at,
            expires_at,
        },
    )?;
    Ok(code)
}

pub(super) fn mode(record: Option<&Record>) -> Mode {
    match record {
        None => Mode::Legacy,
        Some(Record::Enrollment { .. }) => Mode::Enrollment,
        Some(Record::Account { .. }) => Mode::Account,
    }
}

pub(super) fn candidate(
    record: &Record,
    code: &str,
    username: &str,
    password: &str,
) -> Result<Option<Record>> {
    let Record::Enrollment {
        verifier,
        issued_at,
        expires_at,
    } = record
    else {
        return Ok(None);
    };
    let at = now()?;
    if code.len() != 47
        || !code.starts_with("swe_")
        || at < *issued_at
        || at >= *expires_at
        || hmac::verify(
            &hmac::Key::new(hmac::HMAC_SHA256, code.as_bytes()),
            b"soulsteads-messaging/owner-enrollment/v1",
            verifier,
        )
        .is_err()
        || !valid_username(username)
        || !valid_password(password)
    {
        return Ok(None);
    }
    let salt = random::<16>()?;
    let mut verifier = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        ITERATIONS,
        &salt,
        password.as_bytes(),
        &mut verifier,
    );
    Ok(Some(Record::Account {
        username: username.to_owned(),
        kdf_version: 1,
        salt,
        verifier,
    }))
}

pub(super) fn verify(record: Option<&Record>, username: &str, password: &str) -> bool {
    let Some(Record::Account {
        username: expected,
        kdf_version: 1,
        salt,
        verifier,
    }) = record
    else {
        return false;
    };
    if !valid_username(username) || !valid_password(password) {
        return false;
    }
    let valid = pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA256,
        ITERATIONS,
        salt,
        password.as_bytes(),
        verifier,
    )
    .is_ok();
    valid && username == expected
}

/// An enrollment that expired while the password was being derived is an
/// ordinary rejected attempt, not an ambiguous publication.
pub(super) fn enrollment_active(record: &Record) -> bool {
    matches!(
        record,
        Record::Enrollment { issued_at, expires_at, .. }
            if now().is_ok_and(|at| at >= *issued_at && at < *expires_at)
    )
}

pub(super) fn commit_account(disk: &Disk, pending: &Record, account: &Record) -> Result<()> {
    let Record::Enrollment {
        issued_at,
        expires_at,
        ..
    } = pending
    else {
        anyhow::bail!("Invalid owner enrollment transition")
    };
    let at = now()?;
    ensure!(
        matches!(account, Record::Account { .. }) && at >= *issued_at && at < *expires_at,
        "Invalid owner enrollment transition"
    );
    publish(disk, Some(pending), account)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    #[test]
    fn expired_enrollment_is_inactive() {
        let at = now().unwrap();
        let record = |issued_at| Record::Enrollment {
            verifier: [0; 32],
            issued_at,
            expires_at: issued_at + TTL,
        };
        assert!(enrollment_active(&record(at)));
        assert!(!enrollment_active(&record(at - TTL - 1)));
        assert!(!enrollment_active(&record(at + 60)));
    }
    #[test]
    fn automatic_first_enrollment_never_replaces_a_pending_code() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        super::super::issue_access_key(&root, false).unwrap();
        let first = issue_first_enrollment(&root).unwrap();
        let saved = fs::read(root.join(FILE)).unwrap();
        assert!(issue_first_enrollment(&root).is_err());
        assert_eq!(fs::read(root.join(FILE)).unwrap(), saved);
        let replacement = issue_enrollment(&root).unwrap();
        assert_ne!(first, replacement);
        assert_ne!(fs::read(root.join(FILE)).unwrap(), saved);
    }

    #[test]
    fn enrollment_is_private_expiring_replaceable_and_create_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let key = super::super::issue_access_key(&root, false).unwrap();
        let first = issue_enrollment(&root).unwrap();
        let second = issue_enrollment(&root).unwrap();
        assert_ne!(first, second);
        assert!(
            !fs::read_to_string(root.join(FILE))
                .unwrap()
                .contains(&second)
        );
        assert_eq!(
            root.join(FILE).metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let disk = Disk::open(&root, FILE, LIMIT).unwrap();
        let pending = read(&disk).unwrap().unwrap();
        let password = "fixture private passphrase 1234";
        assert!(
            candidate(&pending, &first, "owner", password)
                .unwrap()
                .is_none()
        );
        assert!(
            candidate(&pending, &key, "owner", password)
                .unwrap()
                .is_none()
        );
        assert!(
            candidate(&pending, &second, "owner", "short")
                .unwrap()
                .is_none()
        );
        let expired = Record::Enrollment {
            verifier: code_digest(&second),
            issued_at: now().unwrap() - TTL - 1,
            expires_at: now().unwrap() - 1,
        };
        assert!(
            candidate(&expired, &second, "owner", password)
                .unwrap()
                .is_none()
        );
        let account = candidate(&pending, &second, "owner", password)
            .unwrap()
            .unwrap();
        // If rename happened before a transient directory sync error,
        // require confirmed durable readback before reporting enrollment.
        disk.fail_next_directory_sync();
        commit_account(&disk, &pending, &account).unwrap();
        assert!(commit_account(&disk, &pending, &account).is_err());
        let actual = read(&disk).unwrap().unwrap();
        assert!(verify(Some(&actual), "owner", password));
        assert!(!verify(Some(&actual), "owner", "wrong private passphrase"));
        assert!(!verify(Some(&actual), "other", password));
        assert!(
            !fs::read_to_string(root.join(FILE))
                .unwrap()
                .contains(password)
        );
        drop(disk);
        assert!(issue_enrollment(&root).is_err());
    }
}
