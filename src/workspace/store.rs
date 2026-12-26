//! SQLite authority for private workspace metadata and indexed turns.

use super::{Document, MAX_ACTIVE, MAX_JOURNAL, Turn, TurnState, validate_turn};
use crate::private_journal::Disk;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, limits::Limit, params};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) const JOURNAL: &str = "workspace.json";
const BACKUP: &str = "workspace-v1.json";
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";
const APPLICATION_ID: i32 = 0x5357_5348; // SWSH
const VERSION: i32 = 1;
const PAGE_SIZE: usize = 24;
const MAX_ROW: i32 = 640 * 1024;

pub(super) struct Store {
    db: Connection,
    disk: Disk,
    directory: PathBuf,
    identity: (u64, u64),
}

pub(super) struct Transaction<'a> {
    tx: rusqlite::Transaction<'a>,
    store: &'a Store,
}

#[derive(serde::Serialize)]
pub(super) struct Page {
    pub(super) turns: Vec<Turn>,
    pub(super) before: Option<Uuid>,
}

fn identity(path: &Path) -> Result<Option<(u64, u64)>> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(
                m.is_file() && m.nlink() == 1 && m.mode() & 0o777 == 0o600
                    // SAFETY: geteuid is a side-effect-free process query.
                    && m.uid() == unsafe { libc::geteuid() },
                "Unsafe private workspace database or journal file"
            );
            Ok(Some((m.dev(), m.ino())))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn check_companions(directory: &Path) -> Result<()> {
    for name in ["workspace.json-wal", "workspace.json-shm"] {
        ensure!(
            identity(&directory.join(name))?.is_none(),
            "Unexpected workspace WAL files"
        );
    }
    // A private hot rollback journal is valid after a crash. SQLite recovers it.
    identity(&directory.join("workspace.json-journal"))?;
    Ok(())
}

fn connect(path: &Path) -> Result<Connection> {
    // No CREATE: only the checked canonical file or our exclusive stage can be opened.
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .context("Open private workspace database")?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_ROW)?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; PRAGMA synchronous=EXTRA;",
    )?;
    let mode: String = db.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    ensure!(
        mode == "delete",
        "Unsupported private workspace database journal mode"
    );
    Ok(db)
}

impl Store {
    pub(super) fn owner_disk(&self) -> &Disk {
        &self.disk
    }

    pub(super) fn open(disk: Disk, directory: &Path, initial: Document) -> Result<Self> {
        disk.rebind()?;
        check_companions(directory)?;
        let prefix = disk.read_prefix(SQLITE_HEADER.len())?;
        if prefix.as_deref() != Some(SQLITE_HEADER) {
            ensure!(
                identity(&directory.join("workspace.json-journal"))?.is_none(),
                "Unexpected rollback journal before workspace conversion"
            );
            let legacy = disk.read()?;
            let (mut doc, replace) = if let Some(bytes) = &legacy {
                let doc: Document =
                    serde_json::from_slice(bytes).context("Invalid legacy workspace journal")?;
                doc.validate(&initial.owner)?;
                match disk.read_private(BACKUP, MAX_JOURNAL)? {
                    Some(saved) => ensure!(
                        saved == *bytes,
                        "Legacy workspace backup conflicts with the journal"
                    ),
                    None => disk
                        .write_private(BACKUP, bytes, true)
                        .context("Preserve private legacy workspace backup")?,
                }
                // Also sync when recovering an earlier backup publication with lost acknowledgement.
                disk.sync_directory()?;
                (doc, true)
            } else {
                ensure!(
                    disk.read_private(BACKUP, MAX_JOURNAL)?.is_none(),
                    "Workspace database is missing; restore it explicitly rather than reopening an empty workspace"
                );
                (initial.clone(), false)
            };
            let turns = std::mem::take(&mut doc.turns);
            disk.rebind()?;
            let stage = tempfile::NamedTempFile::new_in(directory)?;
            stage
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
            {
                let db = connect(stage.path())?;
                let tx = db.unchecked_transaction()?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", VERSION)?;
                tx.execute_batch(
                    "CREATE TABLE metadata (
                        singleton INTEGER PRIMARY KEY CHECK (singleton = 1), doc BLOB NOT NULL
                    ) STRICT;
                    CREATE TABLE turns (
                        seq INTEGER PRIMARY KEY,
                        id BLOB NOT NULL UNIQUE CHECK (length(id) = 16),
                        conversation BLOB NOT NULL CHECK (length(conversation) = 16),
                        running INTEGER NOT NULL CHECK (running IN (0, 1)),
                        body BLOB NOT NULL
                    ) STRICT;
                    CREATE INDEX history ON turns(conversation, seq);
                    CREATE UNIQUE INDEX worker ON turns(conversation) WHERE running = 1;",
                )?;
                tx.execute(
                    "INSERT INTO metadata VALUES (1, ?1)",
                    [serde_json::to_vec(&doc)?],
                )?;
                for mut turn in turns {
                    if turn.state == TurnState::Running {
                        turn.state = TurnState::Interrupted;
                    }
                    insert(&tx, &turn)?;
                }
                tx.commit()?;
                db.close().map_err(|(_, error)| error)?;
            }
            // Never replace a changed source. The directory lock fences cooperating services.
            ensure!(
                disk.read()? == legacy,
                "Legacy workspace journal changed during conversion"
            );
            disk.publish_private(JOURNAL, stage, !replace)
                .context("Publish private workspace database")?;
        }
        let path = directory.join(JOURNAL);
        let identity = identity(&path)?.context("Missing private workspace database")?;
        let db = connect(&path)?;
        ensure!(
            db.pragma_query_value(None, "application_id", |r| r.get::<_, i32>(0))?
                == APPLICATION_ID
                && db.pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))? == VERSION,
            "Invalid private workspace database version or identity"
        );
        disk.sync_directory()?;
        let store = Self {
            db,
            disk,
            directory: directory.into(),
            identity,
        };
        let tx = store.begin()?;
        let doc = tx.load(&initial.owner)?;
        for mut turn in tx.running()? {
            ensure!(
                doc.conversations.iter().any(|c| c.id == turn.conversation),
                "Unknown workspace conversation"
            );
            turn.state = TurnState::Interrupted;
            tx.finish(&turn)?;
        }
        tx.commit()?;
        Ok(store)
    }

    /// Read exactly the settled current SQLite journal while retaining its
    /// private directory lock. Never initialize, migrate or recover a journal
    /// from this offline configuration operation.
    pub(super) fn with_stopped_snapshot<T>(
        disk: Disk,
        directory: &Path,
        owner: &str,
        f: impl FnOnce(Option<&Document>) -> Result<T>,
    ) -> Result<T> {
        disk.rebind()?;
        check_companions(directory)?;
        ensure!(identity(&directory.join("workspace.json-journal"))?.is_none(),
            "Settle the Workspace rollback journal before replacing the model");
        let path = directory.join(JOURNAL);
        let Some(expected) = identity(&path)? else {
            ensure!(identity(&directory.join(BACKUP))?.is_none(), "Missing Workspace database");
            // Retain the directory lock even when no chat has yet been created.
            let result = f(None);
            disk.rebind()?;
            return result;
        };
        ensure!(disk.read_prefix(SQLITE_HEADER.len())?.as_deref() == Some(SQLITE_HEADER),
            "Start and stop Messaging to migrate the Workspace journal first");
        let db = Connection::open_with_flags(&path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_ROW)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; PRAGMA query_only=ON;")?;
        ensure!(db.pragma_query_value(None, "application_id", |r| r.get::<_, i32>(0))? == APPLICATION_ID
            && db.pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))? == VERSION
            && db.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))? == "delete",
            "Invalid private Workspace journal");
        let store = Self { db, disk, directory: directory.into(), identity: expected };
        let tx = store.begin()?;
        let doc = tx.load(owner)?;
        ensure!(tx.running()?.is_empty(), "Settle interrupted Workspace turns first");
        let result = f(Some(&doc));
        store.rebind()?;
        result
    }

    fn rebind(&self) -> Result<()> {
        self.disk.rebind()?;
        ensure!(
            identity(&self.directory.join(JOURNAL))? == Some(self.identity),
            "Private workspace database file changed; restart after recovery"
        );
        check_companions(&self.directory)
    }

    pub(super) fn begin(&self) -> Result<Transaction<'_>> {
        self.rebind()?;
        Ok(Transaction {
            tx: self.db.unchecked_transaction()?,
            store: self,
        })
    }
}

const TURN_COLUMNS: &str = "id, conversation, running, body";

fn read_turn(row: &rusqlite::Row<'_>) -> Result<Turn> {
    let turn: Turn = serde_json::from_slice(row.get_ref(3)?.as_blob()?)?;
    ensure!(
        row.get_ref(0)?.as_blob()? == turn.id.as_bytes()
            && row.get_ref(1)?.as_blob()? == turn.conversation.as_bytes()
            && row.get::<_, bool>(2)? == (turn.state == TurnState::Running),
        "Workspace turn identity mismatch"
    );
    validate_turn(&turn)?;
    Ok(turn)
}

fn insert(db: &Connection, turn: &Turn) -> Result<()> {
    validate_turn(turn)?;
    db.execute(
        "INSERT INTO turns(id, conversation, running, body) VALUES (?1, ?2, ?3, ?4)",
        params![
            turn.id.as_bytes(),
            turn.conversation.as_bytes(),
            turn.state == TurnState::Running,
            serde_json::to_vec(turn)?
        ],
    )?;
    Ok(())
}

impl Transaction<'_> {
    pub(super) fn has_turns(&self, conversation: Uuid) -> Result<bool> {
        Ok(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE conversation=?1)",
            [conversation.as_bytes()],
            |row| row.get(0),
        )?)
    }

    pub(super) fn load(&self, owner: &str) -> Result<Document> {
        let doc: Document = self
            .tx
            .query_row("SELECT doc FROM metadata WHERE singleton=1", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .context("Read private workspace metadata")
            .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))?;
        ensure!(
            doc.turns.is_empty(),
            "Unexpected embedded turns in workspace metadata"
        );
        doc.validate(owner)?;
        Ok(doc)
    }

    pub(super) fn save(&self, doc: &Document, owner: &str) -> Result<()> {
        ensure!(
            doc.turns.is_empty(),
            "Embedded turns cannot be written to workspace metadata"
        );
        doc.validate(owner)?;
        ensure!(
            self.tx.execute(
                "UPDATE metadata SET doc=?1 WHERE singleton=1",
                [serde_json::to_vec(doc)?]
            )? == 1,
            "Missing private workspace metadata"
        );
        Ok(())
    }

    pub(super) fn insert(&self, turn: &Turn) -> Result<()> {
        insert(&self.tx, turn)
    }

    pub(super) fn finish(&self, turn: &Turn) -> Result<()> {
        validate_turn(turn)?;
        ensure!(
            turn.state != TurnState::Running,
            "Workspace turn result must be terminal"
        );
        ensure!(
            self.tx.execute(
                "UPDATE turns SET running=0, body=?1 WHERE id=?2 AND conversation=?3 AND running=1",
                params![
                    serde_json::to_vec(turn)?,
                    turn.id.as_bytes(),
                    turn.conversation.as_bytes()
                ]
            )? == 1,
            "Workspace terminal update did not match a running turn"
        );
        Ok(())
    }

    pub(super) fn get(&self, id: Uuid) -> Result<Option<Turn>> {
        Ok(self
            .read(
                &format!("SELECT {TURN_COLUMNS} FROM turns WHERE id=?1"),
                [id.as_bytes()],
            )?
            .pop())
    }

    pub(super) fn running(&self) -> Result<Vec<Turn>> {
        let rows = self.read(
            &format!("SELECT {TURN_COLUMNS} FROM turns WHERE running=1 LIMIT ?1"),
            [(MAX_ACTIVE + 1) as i64],
        )?;
        ensure!(rows.len() <= MAX_ACTIVE, "Too many active workspace turns");
        Ok(rows)
    }

    pub(super) fn page(&self, conversation: Uuid, before: Option<Uuid>) -> Result<Option<Page>> {
        let limit = (PAGE_SIZE + 1) as i64;
        let mut turns = if let Some(cursor) = before {
            let position = self
                .tx
                .query_row(
                    "SELECT seq FROM turns WHERE id=?1 AND conversation=?2",
                    params![cursor.as_bytes(), conversation.as_bytes()],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?;
            let Some(position) = position else {
                return Ok(None);
            };
            self.read(&format!("SELECT {TURN_COLUMNS} FROM turns WHERE conversation=?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3"),
                params![conversation.as_bytes(), position, limit])?
        } else {
            self.read(&format!("SELECT {TURN_COLUMNS} FROM turns WHERE conversation=?1 ORDER BY seq DESC LIMIT ?2"),
                params![conversation.as_bytes(), limit])?
        };
        let before = if turns.len() > PAGE_SIZE {
            turns.pop();
            turns.last().map(|turn| turn.id)
        } else {
            None
        };
        turns.reverse();
        Ok(Some(Page { turns, before }))
    }

    fn read(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Turn>> {
        let mut query = self.tx.prepare_cached(sql)?;
        let mut rows = query.query(args)?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            result.push(read_turn(row)?);
        }
        Ok(result)
    }

    pub(super) fn commit(self) -> Result<()> {
        self.store.rebind()?;
        self.tx.commit()?;
        self.store.rebind()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::server::Settings;

    #[test]
    fn stopped_model_snapshot_never_initializes_or_rewrites_history() {
        use crate::workspace::server::Conversation;
        let directory = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap();
        let disk = || Disk::open(&path, JOURNAL, MAX_JOURNAL).unwrap();
        Store::with_stopped_snapshot(disk(), &path, "fixture-owner", |doc| {
            assert!(doc.is_none());
            assert!(Disk::open(&path, JOURNAL, MAX_JOURNAL).is_err());
            Ok(())
        }).unwrap();
        assert!(!path.join(JOURNAL).exists());
        let chat = Uuid::new_v4();
        let initial = Document {
            version: 1, owner: "fixture-owner".into(),
            settings: Settings { revision: 1, default_agent: None, show_live_progress: true },
            conversations: vec![Conversation { id: chat, agent: "local".into(),
                title: "Previous model conversation".into(), archived: false, revision: 1,
                creation: None, home_link: None, backend: None }],
            turns: vec![],
        };
        let store = Store::open(disk(), &path, initial).unwrap();
        let turn = Turn { id: Uuid::new_v4(), conversation: chat, state: TurnState::Running,
            text: "fixture question".into(), attachments: 0, reply: String::new(), reply_truncated: false };
        let tx = store.begin().unwrap();
        tx.insert(&turn).unwrap();
        tx.commit().unwrap();
        drop(store);
        let original = fs::read(path.join(JOURNAL)).unwrap();
        assert!(Store::with_stopped_snapshot(disk(), &path, "fixture-owner", |_| -> Result<()> {
            panic!("running journal must refuse replacement")
        }).is_err());
        assert_eq!(fs::read(path.join(JOURNAL)).unwrap(), original);
        // Normal startup settles the interrupted turn; snapshot itself never does.
        let reopened = Store::open(disk(), &path, Document {
            version: 1, owner: "fixture-owner".into(),
            settings: Settings { revision: 1, default_agent: None, show_live_progress: true },
            conversations: vec![], turns: vec![],
        }).unwrap();
        drop(reopened);
        let settled = fs::read(path.join(JOURNAL)).unwrap();
        Store::with_stopped_snapshot(disk(), &path, "fixture-owner", |doc| {
            assert_eq!(doc.unwrap().conversations[0].id, chat);
            assert!(Disk::open(&path, JOURNAL, MAX_JOURNAL).is_err());
            Ok(())
        }).unwrap();
        assert_eq!(fs::read(path.join(JOURNAL)).unwrap(), settled);
        assert!(Store::with_stopped_snapshot(disk(), &path, "different-owner", |_| -> Result<()> {
            panic!("owner mismatch must refuse replacement")
        }).is_err());
    }

    #[test]
    fn lost_backup_publication_ack_retries_without_changing_legacy_bytes() {
        let directory = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = directory.path().canonicalize().unwrap();
        let initial = Document {
            version: 1,
            owner: "fixture-owner".into(),
            settings: Settings {
                revision: 1,
                default_agent: None,
                show_live_progress: true,
            },
            conversations: vec![],
            turns: vec![],
        };
        let legacy = serde_json::to_vec_pretty(&initial).unwrap();
        let disk = Disk::open(&path, JOURNAL, MAX_JOURNAL).unwrap();
        disk.write(&legacy, true).unwrap();
        disk.fail_next_directory_sync();
        assert!(Store::open(disk, &path, initial.clone()).is_err());
        assert_eq!(fs::read(path.join(JOURNAL)).unwrap(), legacy);
        assert_eq!(fs::read(path.join(BACKUP)).unwrap(), legacy);
        let disk = Disk::open(&path, JOURNAL, MAX_JOURNAL).unwrap();
        let store = Store::open(disk, &path, initial).unwrap();
        assert!(
            fs::read(path.join(JOURNAL))
                .unwrap()
                .starts_with(SQLITE_HEADER)
        );
        assert_eq!(fs::read(path.join(BACKUP)).unwrap(), legacy);
        assert_eq!(
            store
                .begin()
                .unwrap()
                .load("fixture-owner")
                .unwrap()
                .settings
                .revision,
            1
        );
    }
}
