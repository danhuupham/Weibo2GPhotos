//! Test-only durable remote. A second commit creates a second object even for
//! identical bytes. Album membership, by contrast, is idempotent by object ID.

use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::dedup::calculate_sha1_hash;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::RpcBackend;
use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};

pub(super) const ALBUM: &str = "synthetic-bound-album";

#[derive(Default)]
pub(super) enum Mode {
    #[default]
    Online,
    StageError(RpcError),
    ReverseStagePair(Arc<StageOrder>),
    CommitReplyLost(RpcError),
    PartialReplyLost {
        seed: u64,
        epoch: u8,
    },
    LookupOffline,
    CommitInvisible,
    HoldWriterAfterCommit {
        state: PathBuf,
        locked: mpsc::SyncSender<()>,
    },
    AttachOffline,
    AttachNotFound {
        lookup_offline: bool,
    },
    MixedAttachNotFound {
        blocked: String,
        lookup_failure: Option<RpcError>,
    },
    StopAfterCommit(StopEvent),
    StopDuringConflict(StopEvent),
    SplitThenStop(StopEvent),
    ExitAt(String),
}

/// Force both real Stage 1 workers to be active before the second input
/// finishes its stage. The first cannot produce a ticket until that happens.
pub(super) struct StageOrder {
    delayed: u64,
    state: Mutex<(bool, Vec<u64>)>,
    changed: Condvar,
}

impl StageOrder {
    pub(super) fn new(delayed: u64) -> Self {
        Self {
            delayed,
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn finish(&self, sequence: u64) {
        let mut state = self.state.lock().unwrap();
        let delayed = sequence == self.delayed;
        if delayed {
            state.0 = true;
            self.changed.notify_all();
        }
        let (mut state, timeout) = self
            .changed
            .wait_timeout_while(state, Duration::from_secs(8), |s| {
                if delayed { s.1.is_empty() } else { !s.0 }
            })
            .unwrap();
        assert!(
            !timeout.timed_out(),
            "both Stage 1 workers must reach the rendezvous"
        );
        state.1.push(sequence);
        self.changed.notify_all();
    }

    pub(super) fn observed(&self) -> Vec<u64> {
        self.state.lock().unwrap().1.clone()
    }
}

pub(super) struct Ledger {
    conn: Mutex<Connection>,
    mode: Mutex<Mode>,
    held_writer: Mutex<Option<Connection>>,
}

impl Ledger {
    pub(super) fn open(path: &Path, mode: Mode) -> Self {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS objects(id INTEGER PRIMARY KEY, hash BLOB NOT NULL, name TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS object_hash ON objects(hash);
            CREATE TABLE IF NOT EXISTS membership(key TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS events(kind TEXT NOT NULL);").unwrap();
        Self {
            conn: Mutex::new(conn),
            mode: Mutex::new(mode),
            held_writer: Mutex::new(None),
        }
    }

    pub(super) fn change_only_object_id(&self) {
        let conn = self.conn.lock().unwrap();
        assert_eq!(
            conn.execute("UPDATE objects SET id=2 WHERE id=1", [])
                .unwrap(),
            1
        );
    }

    pub(super) fn release_writer(&self) {
        drop(
            self.held_writer
                .lock()
                .unwrap()
                .take()
                .expect("contending writer held"),
        );
    }

    fn forbid<T>(&self, operation: &str) -> Result<T, RpcError> {
        // Keep an independent durable violation even if the worker handles
        // this error and continues with another operation.
        self.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO events(kind) VALUES('forbidden:' || ?1)",
                [operation],
            )
            .unwrap();
        Err(RpcError::Other(format!(
            "unauthorized synthetic provider operation: {operation}"
        )))
    }

    pub(super) fn counts(&self) -> (usize, usize, usize) {
        let (objects, members, stages, forbidden): (i64, i64, i64, i64) = self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT (SELECT count(*) FROM objects),
              (SELECT count(*) FROM membership), (SELECT count(*) FROM events WHERE kind='stage'),
              (SELECT count(*) FROM events WHERE kind LIKE 'forbidden:%')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(forbidden, 0, "the fake observed an out-of-scope operation");
        (
            usize::try_from(objects).unwrap(),
            usize::try_from(members).unwrap(),
            usize::try_from(stages).unwrap(),
        )
    }

    pub(super) fn verify(&self, name: &str, key: &str, hash: &[u8]) {
        let conn = self.conn.lock().unwrap();
        let keys: Vec<String> = conn
            .prepare("SELECT 'item-'||id FROM objects WHERE name=?1 AND hash=?2 ORDER BY id")
            .unwrap()
            .query_map(params![name, hash], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(keys, [key], "duplicate or mismatched remote object: {name}");
        let attached: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM membership WHERE key=?1)",
                [key],
                |r| r.get(0),
            )
            .unwrap();
        assert!(attached, "missing membership for {key}");
    }

    fn cut(&self, point: &str) {
        if matches!(&*self.mode.lock().unwrap(), Mode::ExitAt(want) if want == point) {
            super::exit_worker_without_cleanup();
        }
    }
}

pub(super) fn offline() -> RpcError {
    RpcError::Transport {
        message: "synthetic timeout".into(),
        is_timeout: true,
        url: None,
    }
}

pub(super) fn http(status: u16) -> RpcError {
    RpcError::HttpStatus {
        status,
        url: "https://fixture.invalid/".into(),
        body: String::new(),
        retry_after: None,
    }
}

// Independent reproducible per-item fate. No wall clock, global randomness, or
// dependency on which stage/worker yields first.
fn selected(seed: u64, epoch: u8, item: &CommitItem) -> bool {
    let scenario = item
        .file_name
        .strip_prefix("selected-")
        .and_then(|s| s.strip_suffix(".jpg"))
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap();
    match scenario % 32 {
        0 => true,  // positive control: commits in the first lossy epoch
        1 => false, // negative control: remains pending until the clean epoch
        _ => {
            let bits = u64::from_le_bytes(item.sha1_hash[..8].try_into().unwrap()) ^ seed;
            bits.rotate_right(u32::from(epoch) * 11) & 1 == 0
        }
    }
}

impl RpcBackend for Ledger {
    fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        match &*self.mode.lock().unwrap() {
            Mode::MixedAttachNotFound {
                lookup_failure: Some(err),
                ..
            } => return Err(err.clone()),
            Mode::LookupOffline
            | Mode::AttachNotFound {
                lookup_offline: true,
            } => return Err(offline()),
            Mode::CommitInvisible => return Ok(None),
            _ => {}
        }
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT 'item-'||id FROM objects WHERE hash=?1 ORDER BY id LIMIT 1",
                [sha1_hash],
                |r| r.get(0),
            )
            .optional()
            .unwrap())
    }

    fn upload_file(
        &self,
        data: &[u8],
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.cut("staging");
        let order = match &*self.mode.lock().unwrap() {
            Mode::ReverseStagePair(order) => Some(Arc::clone(order)),
            _ => None,
        };
        if let Some(order) = order {
            order.finish(u64::from_le_bytes(data.try_into().unwrap()));
        }
        if file_size != data.len() {
            return self.forbid("incorrect staged content length");
        }
        let (hash, expected) = calculate_sha1_hash(data);
        if sha_hash_b64 != expected {
            return self.forbid("incorrect staged content hash");
        }
        self.conn
            .lock()
            .unwrap()
            .execute("INSERT INTO events VALUES ('stage')", [])
            .unwrap();
        let mut mode = self.mode.lock().unwrap();
        if matches!(*mode, Mode::StageError(_))
            && let Mode::StageError(error) = std::mem::take(&mut *mode)
        {
            return Err(error);
        }
        Ok(ScottyTicket {
            status: 1,
            session_token: hash,
            ..Default::default()
        })
    }

    fn commit_upload(&self, item: &CommitItem, quality: UploadQuality) -> Result<String, RpcError> {
        self.commit_uploads(std::slice::from_ref(item), quality)
            .map(|keys| keys[0].clone().unwrap())
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        _: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        self.cut("before-commit");
        let mut mode = self.mode.lock().unwrap();
        if let Mode::StopDuringConflict(stop) = &*mode {
            // One conflict while the request is actually in flight. If retried
            // after Stop the event count exposes it, even if it fails again.
            self.conn
                .lock()
                .unwrap()
                .execute("INSERT INTO events VALUES ('conflict')", [])
                .unwrap();
            stop.set();
            return Err(http(409));
        }
        if matches!(*mode, Mode::SplitThenStop(_)) && items.len() > 1 {
            // Definitive request rejection: ask the real worker to isolate leaves.
            return Err(http(400));
        }
        if items
            .iter()
            .any(|item| item.sha1_hash != item.ticket.session_token)
        {
            return self.forbid("upload ticket does not match committed content hash");
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        let mut keys = vec![None; items.len()];
        // Out-of-order server work, but protocol response positions still match input.
        for (index, item) in items.iter().enumerate().rev() {
            if let Mode::PartialReplyLost { seed, epoch } = *mode
                && !selected(seed, epoch, item)
            {
                continue;
            }
            tx.execute(
                "INSERT INTO objects(hash,name) VALUES(?1,?2)",
                params![item.sha1_hash, item.file_name],
            )
            .unwrap();
            keys[index] = Some(format!("item-{}", tx.last_insert_rowid()));
        }
        tx.commit().unwrap();
        drop(conn);
        if matches!(*mode, Mode::CommitReplyLost(_))
            && let Mode::CommitReplyLost(e) = std::mem::take(&mut *mode)
        {
            return Err(e);
        }
        if matches!(*mode, Mode::PartialReplyLost { .. } | Mode::CommitInvisible) {
            return Err(offline());
        }
        if let Mode::HoldWriterAfterCommit { state, locked } = &*mode {
            let writer = Connection::open(state).unwrap();
            writer.execute_batch("BEGIN IMMEDIATE").unwrap();
            *self.held_writer.lock().unwrap() = Some(writer);
            locked.send(()).unwrap();
        }
        if let Mode::StopAfterCommit(stop) | Mode::SplitThenStop(stop) = &*mode {
            stop.set();
        }
        drop(mode);
        self.cut("after-commit");
        Ok(keys)
    }

    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        if album_media_key != ALBUM {
            return self.forbid(&format!(
                "unexpected attachment destination: {album_media_key}"
            ));
        }
        self.cut("before-attach");
        match &*self.mode.lock().unwrap() {
            Mode::MixedAttachNotFound { blocked, .. } if media_keys.contains(blocked) => {
                return Err(http(404));
            }
            Mode::AttachOffline => return Err(http(503)),
            Mode::AttachNotFound { .. } => return Err(http(404)),
            _ => {}
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        for key in media_keys {
            let exists = key
                .strip_prefix("item-")
                .and_then(|id| id.parse::<i64>().ok())
                .is_some_and(|id| {
                    tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM objects WHERE id=?1)",
                        [id],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap()
                });
            if !exists {
                // The whole invalid attachment rolls back. Release the lock
                // before writing the sticky assertion failure to the ledger.
                drop(tx);
                drop(conn);
                return self.forbid(&format!("attachment references missing object: {key}"));
            }
            tx.execute("INSERT OR IGNORE INTO membership VALUES(?1)", [key])
                .unwrap();
        }
        tx.commit().unwrap();
        drop(conn);
        self.cut("after-attach");
        Ok(())
    }
    fn get_collection_page(
        &self,
        album_id: &str,
        page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        if album_id != ALBUM || !page_token.is_empty() {
            return self.forbid(&format!(
                "unexpected collection page: {album_id}/{page_token}"
            ));
        }
        Ok(serde_json::json!([null, []]))
    }
    fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
        self.forbid("create album")
    }
    fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
        self.forbid("enumerate library")
    }
    fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
        self.forbid("enumerate library")
    }
    fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
        self.forbid("set caption")
    }
    fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
        self.forbid("set favorite")
    }
    fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
        self.forbid("set favorites")
    }
    fn move_remote_media_to_trash(&self, _: &[String]) -> Result<(), RpcError> {
        self.forbid("trash media")
    }
    fn restore_remote_media_from_trash(&self, _: &[String]) -> Result<(), RpcError> {
        self.forbid("restore media")
    }
    fn set_archived(&self, _: &[String], _: bool) -> Result<(), RpcError> {
        self.forbid("set archive state")
    }
    fn set_collection_cover(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.forbid("set collection cover")
    }
    fn reorder_collection_by_timestamp(
        &self,
        _: &str,
        _: bool,
    ) -> Result<serde_json::Value, RpcError> {
        self.forbid("reorder collection")
    }
    fn remove_collections(&self, _: &[String]) -> Result<(), RpcError> {
        self.forbid("remove collections")
    }
    fn remove_items_from_album(&self, _: &[String]) -> Result<(), RpcError> {
        self.forbid("remove album members")
    }
    fn rename_album(&self, _: &str, _: &str) -> Result<(), RpcError> {
        self.forbid("rename album")
    }
}
