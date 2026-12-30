use std::path::Path;
use std::sync::Mutex;

use chrono::Utc;
use copywraith_core::models::{ClipboardEntry, ClipboardFlavors, ContentType};
use rusqlite::{params, Connection, OptionalExtension};
use ulid::Ulid;

use crate::models::Settings;

const ENTRY_SELECT_COLUMNS: &str =
    "id, content_type, text_content, text_plain, text_html, text_rtf, blob_hash, blob_size, source_app, starred, sensitive, created_at, updated_at";

/// How long a deleted entry stays in the local graveyard before purge.
const GRAVEYARD_RETENTION_HOURS: i64 = 24;

/// A soft-deleted entry waiting in the graveyard, with the time it was deleted.
#[derive(Debug, Clone)]
pub struct DeletedEntry {
    pub entry: ClipboardEntry,
    pub deleted_at: chrono::DateTime<Utc>,
}

/// What happened when a pulled entry matched an existing local content hash.
pub enum RemoteReconcile {
    /// No local row has this content hash; continue with a normal insert.
    NotFound,
    /// The local row is active and stays as it is (apart from a reconciled star).
    Existing,
    /// A graveyard row came back because the remote copy is newer.
    Revived,
}

/// How long after a local deletion a remote copy must be updated before it
/// revives the row. `updated_at` is the server's clock while `deleted_at` is
/// this device's, so a small skew must not let an older remote copy bring a
/// just-deleted password back.
const REMOTE_REVIVE_MARGIN_MINUTES: i64 = 2;

fn graveyard_cutoff(now: chrono::DateTime<Utc>) -> chrono::DateTime<Utc> {
    now - chrono::Duration::hours(GRAVEYARD_RETENTION_HOURS)
}

pub struct LocalStorage {
    db: Mutex<Connection>,
    blob_dir: std::path::PathBuf,
}

/// The server's identity for an entry being pulled into local storage.
///
/// Pulled rows used to be inserted through the local capture path, which minted
/// a fresh ULID and stamped `created_at`/`updated_at` with the time of the pull.
/// Because the server returns newest-first and the client walks pages in that
/// order, the *oldest* server entry was inserted last and so received the
/// *newest* local timestamp — a fresh install displayed its history in reverse,
/// and "paste most recent" picked the wrong item.
///
/// Carrying the server's id and timestamps through keeps one entry the same
/// entry on every device, and keeps the list in true chronological order.
#[derive(Debug, Clone, Copy)]
pub struct RemoteEntryIdentity<'a> {
    pub id: &'a str,
    pub created_at: chrono::DateTime<Utc>,
    pub updated_at: chrono::DateTime<Utc>,
}

/// Parse a SQLite row (with the standard entry SELECT columns) into a ClipboardEntry.
fn row_to_entry(row: &rusqlite::Row) -> rusqlite::Result<ClipboardEntry> {
    let content_type = row
        .get::<_, String>(1)?
        .parse::<ContentType>()
        .unwrap_or(ContentType::Text);
    let legacy_text_content: Option<String> = row.get(2)?;
    let flavors = ClipboardFlavors {
        text_plain: row.get(3)?,
        text_html: row.get(4)?,
        text_rtf: row.get(5)?,
        file_list: None,
    }
    .merge_legacy(content_type, legacy_text_content.as_deref());
    let sensitive = row.get::<_, i32>(10)? != 0 || flavors.contains_sensitive_data();

    Ok(ClipboardEntry {
        id: row.get(0)?,
        content_type,
        text_content: legacy_text_content.or_else(|| flavors.to_legacy_text_content(content_type)),
        blob_hash: row.get(6)?,
        blob_size: row.get::<_, Option<i64>>(7)?.map(|s| s as u64),
        source_app: row.get(8)?,
        flavors,
        starred: row.get::<_, i32>(9)? != 0,
        sensitive,
        created_at: row
            .get::<_, String>(11)?
            .parse()
            .unwrap_or_else(|_| Utc::now()),
        updated_at: row
            .get::<_, String>(12)?
            .parse()
            .unwrap_or_else(|_| Utc::now()),
    })
}

fn row_to_deleted_entry(row: &rusqlite::Row) -> rusqlite::Result<DeletedEntry> {
    let entry = row_to_entry(row)?;
    // By name, because the shared column list can grow.
    let deleted_at = row
        .get::<_, String>("deleted_at")?
        .parse::<chrono::DateTime<Utc>>()
        .unwrap_or_else(|_| Utc::now());
    Ok(DeletedEntry { entry, deleted_at })
}

/// Escape SQL LIKE wildcards so user input matches literally.
fn escape_like_pattern(query: &str) -> String {
    query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn has_entries_column(conn: &Connection, column: &str) -> bool {
    conn.prepare(&format!("SELECT {} FROM entries LIMIT 0", column))
        .is_ok()
}

fn ensure_entries_column(
    conn: &Connection,
    column: &str,
    definition_sql: &str,
) -> anyhow::Result<()> {
    if has_entries_column(conn, column) {
        return Ok(());
    }

    conn.execute_batch(&format!(
        "ALTER TABLE entries ADD COLUMN {} {};",
        column, definition_sql
    ))?;
    Ok(())
}

fn backfill_flavor_columns(conn: &Connection) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE entries
         SET text_plain = text_content
         WHERE text_plain IS NULL AND content_type = 'text' AND text_content IS NOT NULL",
        [],
    )?;
    conn.execute(
        "UPDATE entries
         SET text_html = text_content
         WHERE text_html IS NULL AND content_type = 'html' AND text_content IS NOT NULL",
        [],
    )?;
    conn.execute(
        "UPDATE entries
         SET text_rtf = text_content
         WHERE text_rtf IS NULL AND content_type = 'rtf' AND text_content IS NOT NULL",
        [],
    )?;

    // Keep startup migrations lightweight: avoid loading and rewriting the entire
    // history table on every launch. We only fill clearly-missing search_text
    // values here; new and updated entries always compute search_text at write
    // time.
    conn.execute(
        "UPDATE entries
         SET search_text = COALESCE(text_plain, text_content)
         WHERE search_text IS NULL
           AND content_type = 'text'
           AND (text_plain IS NOT NULL OR text_content IS NOT NULL)",
        [],
    )?;

    conn.execute(
        "UPDATE entries
         SET search_text = COALESCE(text_html, text_content)
         WHERE search_text IS NULL
           AND content_type = 'html'
           AND (text_html IS NOT NULL OR text_content IS NOT NULL)",
        [],
    )?;

    conn.execute(
        "UPDATE entries
         SET search_text = COALESCE(text_rtf, text_content)
         WHERE search_text IS NULL
           AND content_type = 'rtf'
           AND (text_rtf IS NOT NULL OR text_content IS NOT NULL)",
        [],
    )?;

    Ok(())
}

impl LocalStorage {
    pub fn new(data_dir: &Path) -> anyhow::Result<Self> {
        let db_path = data_dir.join("copywraith.db");
        let blob_dir = data_dir.join("blobs");
        std::fs::create_dir_all(&blob_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&blob_dir, std::fs::Permissions::from_mode(0o700))?;
        }

        let conn = Connection::open(&db_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600))?;
        }
        conn.execute_batch(
            "
            PRAGMA journal_mode=WAL;
            -- Synced rows are not retried after acknowledgment; retain durability.
            PRAGMA synchronous=FULL;
            -- Wait instead of failing immediately when the sync loop and a UI
            -- command reach the database at the same time.
            PRAGMA busy_timeout=5000;

            CREATE TABLE IF NOT EXISTS entries (
                id TEXT PRIMARY KEY,
                content_type TEXT NOT NULL,
                text_content TEXT,
                text_plain TEXT,
                text_html TEXT,
                text_rtf TEXT,
                search_text TEXT,
                blob_hash TEXT,
                blob_size INTEGER,
                content_hash TEXT NOT NULL,
                source_app TEXT,
                starred INTEGER DEFAULT 0,
                sensitive INTEGER DEFAULT 0,
                synced INTEGER DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_entries_updated_at ON entries(updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_entries_starred ON entries(starred) WHERE starred = 1;
            CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_content_hash ON entries(content_hash);
            CREATE INDEX IF NOT EXISTS idx_entries_synced ON entries(synced) WHERE synced = 0;

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )?;

        // Migration: add sensitive column if missing (existing databases)
        ensure_entries_column(&conn, "sensitive", "INTEGER DEFAULT 0")?;

        ensure_entries_column(&conn, "text_plain", "TEXT")?;
        ensure_entries_column(&conn, "text_html", "TEXT")?;
        ensure_entries_column(&conn, "text_rtf", "TEXT")?;
        ensure_entries_column(&conn, "search_text", "TEXT")?;
        // Created only after the column migration above so a database written
        // by an older version opens before the index exists. An older app
        // version does not know about `deleted_at` and will show these rows
        // again until it is updated.
        ensure_entries_column(&conn, "deleted_at", "TEXT")?;

        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_entries_deleted_at
             ON entries(deleted_at) WHERE deleted_at IS NOT NULL;",
        )?;

        backfill_flavor_columns(&conn)?;

        let storage = Self {
            db: Mutex::new(conn),
            blob_dir,
        };
        if let Err(error) = storage.purge_expired_graveyard_at(Utc::now()) {
            log::warn!("Failed to purge expired graveyard entries: {}", error);
        }
        Ok(storage)
    }

    pub fn insert_entry(
        &self,
        content_type: ContentType,
        flavors: &ClipboardFlavors,
        blob_data: Option<&[u8]>,
        content_hash: &str,
        source_app: Option<&str>,
    ) -> anyhow::Result<Option<ClipboardEntry>> {
        let db = self.db.lock().unwrap();

        let resolved_flavors = flavors.clone().merge_legacy(content_type, None);
        let legacy_text_content = resolved_flavors.to_legacy_text_content(content_type);
        let search_text = resolved_flavors.best_plain_text();

        // Check for duplicate
        let existing_id: Option<String> = db
            .query_row(
                "SELECT id FROM entries WHERE content_hash = ?1",
                params![content_hash],
                |row| row.get(0),
            )
            .optional()?;

        if let Some(id) = existing_id {
            let now = Utc::now();
            // Recopying a deleted clip revives it at the top instead of being
            // blocked by the content-hash uniqueness constraint.
            db.execute(
                "UPDATE entries SET updated_at = ?1, deleted_at = NULL WHERE id = ?2",
                params![now.to_rfc3339(), id],
            )?;
            return Ok(None); // Duplicate, moved to top
        }

        let (blob_hash, blob_size) = self.write_blob(blob_data)?;

        let now = Utc::now();
        let id = Ulid::generate().to_string();

        let sensitive = resolved_flavors.contains_sensitive_data();

        db.execute(
            "INSERT INTO entries (id, content_type, text_content, text_plain, text_html, text_rtf, search_text, blob_hash, blob_size, content_hash, source_app, starred, sensitive, synced, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, 0, ?13, ?14)",
            params![
                id,
                content_type.as_str(),
                legacy_text_content,
                resolved_flavors.text_plain,
                resolved_flavors.text_html,
                resolved_flavors.text_rtf,
                search_text,
                blob_hash,
                blob_size.map(|s| s as i64),
                content_hash,
                source_app,
                sensitive as i32,
                now.to_rfc3339(),
                now.to_rfc3339(),
            ],
        )?;

        // params! borrows the payload, so the return needs no second clone.
        Ok(Some(ClipboardEntry {
            id,
            content_type,
            text_content: legacy_text_content,
            blob_hash,
            blob_size,
            source_app: source_app.map(|s| s.to_string()),
            flavors: resolved_flavors,
            starred: false,
            sensitive,
            created_at: now,
            updated_at: now,
        }))
    }

    /// Insert an entry pulled from the server in a single transaction.
    ///
    /// The naive path (`insert_entry` + `set_starred` + marking it synced) issues
    /// three separate implicit transactions, each of which fsyncs. During a bulk
    /// pull that disk time dominates everything else, so the three writes are
    /// committed together here instead.
    ///
    /// Returns `Ok(true)` when a new row was created, or `Ok(false)` when the
    /// entry was already present — matched either by content hash or by the
    /// server id. Re-pulling a known id with different content keeps the
    /// existing row: entries are immutable apart from `starred`, which the
    /// caller reconciles separately.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_remote_entry(
        &self,
        remote: RemoteEntryIdentity<'_>,
        content_type: ContentType,
        flavors: &ClipboardFlavors,
        blob_data: Option<&[u8]>,
        content_hash: &str,
        source_app: Option<&str>,
        starred: bool,
    ) -> anyhow::Result<bool> {
        let resolved_flavors = flavors.clone().merge_legacy(content_type, None);
        let legacy_text_content = resolved_flavors.to_legacy_text_content(content_type);
        let search_text = resolved_flavors.best_plain_text();
        let sensitive = resolved_flavors.contains_sensitive_data();

        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;

        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM entries WHERE content_hash = ?1 OR id = ?2 LIMIT 1",
                params![content_hash, remote.id],
                |row| row.get(0),
            )
            .optional()?;

        if existing_id.is_some() {
            // Already present locally, either by payload or because this exact
            // server row was pulled before. The caller applies remote starred
            // state separately so unpushed local changes are not clobbered.
            tx.commit()?;
            return Ok(false);
        }

        // Serialize blob creation with deletion and skip rejected payloads.
        // The file must exist before committing its row.
        let (blob_hash, blob_size) = self.write_blob(blob_data)?;

        tx.execute(
            "INSERT INTO entries (id, content_type, text_content, text_plain, text_html, text_rtf, search_text, blob_hash, blob_size, content_hash, source_app, starred, sensitive, synced, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1, ?14, ?15)",
            params![
                remote.id,
                content_type.as_str(),
                legacy_text_content,
                resolved_flavors.text_plain,
                resolved_flavors.text_html,
                resolved_flavors.text_rtf,
                search_text,
                blob_hash,
                blob_size.map(|s| s as i64),
                content_hash,
                source_app,
                starred as i32,
                sensitive as i32,
                remote.created_at.to_rfc3339(),
                remote.updated_at.to_rfc3339(),
            ],
        )?;

        tx.commit()?;
        Ok(true)
    }

    /// Write blob bytes into the content-addressed blob directory.
    ///
    /// Returns the `(hash, size)` pair to store on the entry row, or
    /// `(None, None)` when there is no blob.
    fn write_blob(
        &self,
        blob_data: Option<&[u8]>,
    ) -> anyhow::Result<(Option<String>, Option<u64>)> {
        let Some(data) = blob_data else {
            return Ok((None, None));
        };

        let hash = copywraith_core::content::hash_bytes(data);
        // Validate hash before using as filename (defense in depth)
        if !copywraith_core::content::is_valid_hash(&hash) {
            anyhow::bail!("Generated invalid blob hash");
        }

        let blob_path = self.blob_dir.join(&hash);
        if !blob_path.exists() {
            std::fs::write(&blob_path, data)?;
        }

        Ok((Some(hash), Some(data.len() as u64)))
    }

    pub fn has_content_hash(&self, content_hash: &str) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let exists: i64 = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE content_hash = ?1)",
            params![content_hash],
            |row| row.get(0),
        )?;
        Ok(exists != 0)
    }

    pub fn set_starred(&self, id: &str, starred: bool) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE entries SET starred = ?1 WHERE id = ?2",
            params![if starred { 1 } else { 0 }, id],
        )?;
        Ok(())
    }

    pub fn get_entries(
        &self,
        limit: u32,
        offset: u32,
        starred_only: bool,
        search: Option<&str>,
    ) -> anyhow::Result<Vec<ClipboardEntry>> {
        let db = self.db.lock().unwrap();

        let mut conditions = vec!["deleted_at IS NULL".to_string()];
        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if starred_only {
            conditions.push("starred = 1".to_string());
        }

        if let Some(q) = search {
            if !q.is_empty() {
                conditions.push(format!(
                    "search_text LIKE ?{} ESCAPE '\\'",
                    param_values.len() + 1
                ));
                param_values.push(Box::new(format!("%{}%", escape_like_pattern(q))));
            }
        }

        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };

        let sql = format!(
            "SELECT {}
             FROM entries {}
             ORDER BY updated_at DESC
             LIMIT ?{} OFFSET ?{}",
            ENTRY_SELECT_COLUMNS,
            where_clause,
            param_values.len() + 1,
            param_values.len() + 2,
        );

        param_values.push(Box::new(limit as i64));
        param_values.push(Box::new(offset as i64));

        let mut stmt = db.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            param_values.iter().map(|p| p.as_ref()).collect();

        let entries = stmt
            .query_map(param_refs.as_slice(), row_to_entry)?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    pub fn get_entry(&self, id: &str) -> anyhow::Result<Option<ClipboardEntry>> {
        let db = self.db.lock().unwrap();
        let entry = db
            .query_row(
                &format!(
                    "SELECT {} FROM entries WHERE id = ?1 AND deleted_at IS NULL",
                    ENTRY_SELECT_COLUMNS
                ),
                params![id],
                row_to_entry,
            )
            .optional()?;
        Ok(entry)
    }

    pub fn toggle_star(&self, id: &str) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let current: i32 = db.query_row(
            "SELECT starred FROM entries WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        let new_value = if current == 0 { 1 } else { 0 };
        let now = Utc::now();
        db.execute(
            "UPDATE entries SET starred = ?1, synced = 0, updated_at = ?2 WHERE id = ?3",
            params![new_value, now.to_rfc3339(), id],
        )?;
        Ok(new_value == 1)
    }

    pub fn apply_remote_star_state_by_content_hash(
        &self,
        content_hash: &str,
        starred: bool,
    ) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let target = if starred { 1 } else { 0 };

        let row: Option<(i32, i32)> = db
            .query_row(
                "SELECT starred, synced FROM entries WHERE content_hash = ?1",
                params![content_hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let Some((current_starred, synced)) = row else {
            return Ok(false);
        };

        // Keep local pending changes if they have not been pushed yet.
        if synced == 0 || current_starred == target {
            return Ok(false);
        }

        let now = Utc::now();
        let updated = db.execute(
            "UPDATE entries SET starred = ?1, updated_at = ?2 WHERE content_hash = ?3 AND synced = 1",
            params![target, now.to_rfc3339(), content_hash],
        )?;

        Ok(updated > 0)
    }

    /// When a remote entry matches local content, decide whether an active row
    /// stays put (reconciling a server star change) or a graveyard row comes
    /// back because the remote copy was updated after the local deletion.
    pub fn reconcile_remote_entry_by_content_hash(
        &self,
        content_hash: &str,
        remote_updated_at: chrono::DateTime<Utc>,
        remote_starred: bool,
    ) -> anyhow::Result<RemoteReconcile> {
        let mut db = self.db.lock().unwrap();
        let row: Option<(i32, i32, Option<String>, String)> = db
            .query_row(
                "SELECT starred, synced, deleted_at, id FROM entries WHERE content_hash = ?1",
                params![content_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        let Some((current_starred, synced, deleted_at, id)) = row else {
            return Ok(RemoteReconcile::NotFound);
        };

        if let Some(deleted_text) = deleted_at {
            let deleted_at = chrono::DateTime::parse_from_rfc3339(&deleted_text)
                .ok()
                .map(|value| value.with_timezone(&Utc));
            let newer = deleted_at.is_some_and(|deleted_at| {
                remote_updated_at
                    > deleted_at + chrono::Duration::minutes(REMOTE_REVIVE_MARGIN_MINUTES)
            });
            if !newer {
                return Ok(RemoteReconcile::Existing);
            }

            let tx = db.transaction()?;
            tx.execute(
                "UPDATE entries
                 SET deleted_at = NULL, updated_at = ?1, starred = ?2, synced = 1
                 WHERE id = ?3 AND deleted_at IS NOT NULL",
                params![remote_updated_at.to_rfc3339(), remote_starred as i32, id],
            )?;
            tx.commit()?;
            return Ok(RemoteReconcile::Revived);
        }

        // Active row: keep local pending changes if they have not been pushed
        // yet, otherwise apply the server's star.
        let target = if remote_starred { 1 } else { 0 };
        if synced == 0 || current_starred == target {
            return Ok(RemoteReconcile::Existing);
        }
        let now = Utc::now();
        db.execute(
            "UPDATE entries SET starred = ?1, updated_at = ?2
             WHERE content_hash = ?3 AND synced = 1 AND deleted_at IS NULL",
            params![target, now.to_rfc3339(), content_hash],
        )?;
        Ok(RemoteReconcile::Existing)
    }

    /// Move an entry to the local graveyard. It stays restorable for 24 hours
    /// and its blob is kept until the row is purged.
    pub fn delete_entry(&self, id: &str) -> anyhow::Result<bool> {
        self.delete_entry_at(id, Utc::now())
    }

    pub fn delete_entry_at(&self, id: &str, now: chrono::DateTime<Utc>) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        let rows = db.execute(
            "UPDATE entries SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![now.to_rfc3339(), id],
        )?;
        if let Err(error) = self.purge_deleted_locked(&mut db, Some(graveyard_cutoff(now))) {
            log::warn!("Failed to purge expired graveyard entries: {}", error);
        }
        Ok(rows > 0)
    }

    /// Bring a graveyard entry back to its original place in history.
    pub fn restore_entry(&self, id: &str) -> anyhow::Result<bool> {
        self.restore_entry_at(id, Utc::now())
    }

    pub fn restore_entry_at(&self, id: &str, now: chrono::DateTime<Utc>) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        let cutoff = graveyard_cutoff(now);
        if let Err(error) = self.purge_deleted_locked(&mut db, Some(cutoff)) {
            log::warn!("Failed to purge expired graveyard entries: {}", error);
        }
        let rows = db.execute(
            "UPDATE entries SET deleted_at = NULL
             WHERE id = ?1 AND deleted_at IS NOT NULL AND deleted_at >= ?2",
            params![id, cutoff.to_rfc3339()],
        )?;
        Ok(rows > 0)
    }

    /// Entries currently resting in the graveyard, most recently deleted first.
    pub fn get_deleted_entries(&self, limit: u32) -> anyhow::Result<Vec<DeletedEntry>> {
        self.get_deleted_entries_at(limit, Utc::now())
    }

    pub fn get_deleted_entries_at(
        &self,
        limit: u32,
        now: chrono::DateTime<Utc>,
    ) -> anyhow::Result<Vec<DeletedEntry>> {
        let mut db = self.db.lock().unwrap();
        let cutoff = graveyard_cutoff(now);
        if let Err(error) = self.purge_deleted_locked(&mut db, Some(cutoff)) {
            log::warn!("Failed to purge expired graveyard entries: {}", error);
        }
        let mut stmt = db.prepare(&format!(
            "SELECT {}, deleted_at FROM entries
             WHERE deleted_at IS NOT NULL AND deleted_at >= ?1
             ORDER BY deleted_at DESC, id DESC
             LIMIT ?2",
            ENTRY_SELECT_COLUMNS
        ))?;
        let entries = stmt
            .query_map(
                params![cutoff.to_rfc3339(), limit as i64],
                row_to_deleted_entry,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(entries)
    }

    /// Permanently remove graveyard rows deleted before `cutoff` and any blob
    /// files that no remaining row references.
    pub fn purge_graveyard_before(&self, cutoff: chrono::DateTime<Utc>) -> anyhow::Result<usize> {
        let mut db = self.db.lock().unwrap();
        self.purge_deleted_locked(&mut db, Some(cutoff))
    }

    pub fn purge_expired_graveyard_at(&self, now: chrono::DateTime<Utc>) -> anyhow::Result<usize> {
        let mut db = self.db.lock().unwrap();
        self.purge_deleted_locked(&mut db, Some(graveyard_cutoff(now)))
    }

    /// Delete one graveyard row for good and remove its blob if unreferenced.
    pub fn delete_entry_permanently(&self, id: &str) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let blob_hash: Option<String> = db
            .query_row(
                "SELECT blob_hash FROM entries WHERE id = ?1 AND deleted_at IS NOT NULL",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let rows = db.execute(
            "DELETE FROM entries WHERE id = ?1 AND deleted_at IS NOT NULL",
            params![id],
        )?;
        if rows > 0 {
            if let Some(hash) = blob_hash {
                self.remove_blob_if_unreferenced(&db, &hash);
            }
        }
        Ok(rows > 0)
    }

    /// Permanently remove every row currently in the graveyard.
    pub fn empty_graveyard(&self) -> anyhow::Result<usize> {
        let mut db = self.db.lock().unwrap();
        self.purge_deleted_locked(&mut db, None)
    }

    fn purge_deleted_locked(
        &self,
        db: &mut Connection,
        cutoff: Option<chrono::DateTime<Utc>>,
    ) -> anyhow::Result<usize> {
        let tx = db.transaction()?;
        let mut removed_hashes: Vec<String> = Vec::new();
        let removed = if let Some(cutoff) = cutoff {
            let cutoff_text = cutoff.to_rfc3339();
            {
                let mut stmt = tx.prepare(
                    "SELECT blob_hash FROM entries
                     WHERE deleted_at IS NOT NULL AND deleted_at < ?1 AND blob_hash IS NOT NULL",
                )?;
                let hashes = stmt.query_map(params![cutoff_text], |row| row.get::<_, String>(0))?;
                for hash in hashes {
                    removed_hashes.push(hash?);
                }
            }
            tx.execute(
                "DELETE FROM entries WHERE deleted_at IS NOT NULL AND deleted_at < ?1",
                params![cutoff_text],
            )?
        } else {
            {
                let mut stmt = tx.prepare(
                    "SELECT blob_hash FROM entries
                     WHERE deleted_at IS NOT NULL AND blob_hash IS NOT NULL",
                )?;
                let hashes = stmt.query_map([], |row| row.get::<_, String>(0))?;
                for hash in hashes {
                    removed_hashes.push(hash?);
                }
            }
            tx.execute("DELETE FROM entries WHERE deleted_at IS NOT NULL", [])?
        };
        tx.commit()?;

        for hash in removed_hashes {
            self.remove_blob_if_unreferenced(db, &hash);
        }

        Ok(removed)
    }

    fn remove_blob_if_unreferenced(&self, db: &Connection, hash: &str) {
        if !copywraith_core::content::is_valid_hash(hash) {
            return;
        }
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE blob_hash = ?1",
                params![hash],
                |row| row.get(0),
            )
            .unwrap_or(1);
        if count == 0 {
            let _ = std::fs::remove_file(self.blob_dir.join(hash));
        }
    }

    pub fn get_blob(&self, hash: &str) -> anyhow::Result<Option<Vec<u8>>> {
        if !copywraith_core::content::is_valid_hash(hash) {
            anyhow::bail!("Invalid blob hash: {}", hash);
        }
        let blob_path = self.blob_dir.join(hash);
        if blob_path.exists() {
            Ok(Some(std::fs::read(&blob_path)?))
        } else {
            Ok(None)
        }
    }

    pub fn get_most_recent_entry(&self) -> anyhow::Result<Option<ClipboardEntry>> {
        let db = self.db.lock().unwrap();
        let entry = db
            .query_row(
                &format!(
                    "SELECT {} FROM entries WHERE deleted_at IS NULL
                     ORDER BY updated_at DESC LIMIT 1",
                    ENTRY_SELECT_COLUMNS
                ),
                [],
                row_to_entry,
            )
            .optional()?;
        Ok(entry)
    }

    pub fn get_unsynced_entries(&self) -> anyhow::Result<Vec<ClipboardEntry>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare(&format!(
            "SELECT {} FROM entries WHERE synced = 0 AND deleted_at IS NULL
             ORDER BY created_at ASC LIMIT 50",
            ENTRY_SELECT_COLUMNS
        ))?;

        let entries = stmt
            .query_map([], row_to_entry)?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Mark an entry synced, but only if it still has the `updated_at` that was
    /// pushed.
    ///
    /// If the row changed while its push was in flight, the server has an
    /// older state; acknowledging it would drop the newer local change from the
    /// push queue for good. Returns whether the row was marked.
    ///
    /// Required invariant: every write that clears `synced` must also move
    /// `updated_at` to a fresh timestamp (today only `toggle_star` does both;
    /// new rows start unsynced). A writer that clears `synced` without it would
    /// let a stale acknowledgement drop its change.
    pub fn mark_synced_if_unchanged(
        &self,
        id: &str,
        pushed_updated_at: chrono::DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        // One transaction, so the check and the update cannot be separated by
        // another connection (a second app instance shares the file).
        let tx = db.transaction()?;
        let current: Option<String> = tx
            .query_row(
                "SELECT updated_at FROM entries WHERE id = ?1 AND deleted_at IS NULL",
                params![id],
                |row| row.get(0),
            )
            .optional()?;

        // Compare parsed instants, not strings, so a stored timestamp in a
        // different but equivalent RFC 3339 form still matches.
        // An unparsable value is reported rather than read as "changed", which
        // would keep the row queued forever without a trace.
        let unchanged = match current.as_deref() {
            Some(value) => {
                chrono::DateTime::parse_from_rfc3339(value).map_err(|error| {
                    anyhow::anyhow!("entry {id} has an unparsable updated_at ({error})")
                })? == pushed_updated_at
            }
            None => false,
        };
        if !unchanged {
            return Ok(false);
        }

        tx.execute("UPDATE entries SET synced = 1 WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn get_settings(&self) -> Settings {
        let db = self.db.lock().unwrap();
        let defaults = Settings::default();
        let server_url_primary = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'server_url_primary'",
                [],
                |row| row.get::<_, String>(0),
            )
            .or_else(|_| {
                // Backward compatibility for older clients that only stored one server URL.
                db.query_row(
                    "SELECT value FROM settings WHERE key = 'server_url'",
                    [],
                    |row| row.get::<_, String>(0),
                )
            })
            .unwrap_or_default();
        let server_url_fallback = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'server_url_fallback'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap_or_default();
        let api_key = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'api_key'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap_or_default();
        let shortcut_toggle_popup = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'shortcut_toggle_popup'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap_or(defaults.shortcut_toggle_popup);
        let shortcut_starred_popup = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'shortcut_starred_popup'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap_or(defaults.shortcut_starred_popup);
        let shortcut_paste_plaintext = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'shortcut_paste_plaintext'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap_or(defaults.shortcut_paste_plaintext);
        let shizuku_clipboard_enabled = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'shizuku_clipboard_enabled'",
                [],
                |row| row.get::<_, String>(0),
            )
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(defaults.shizuku_clipboard_enabled);
        Settings {
            server_url_primary,
            server_url_fallback,
            api_key,
            shortcut_toggle_popup,
            shortcut_starred_popup,
            shortcut_paste_plaintext,
            shizuku_clipboard_enabled,
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute_batch("BEGIN")?;
        let result = (|| -> anyhow::Result<()> {
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('server_url_primary', ?1)",
                params![settings.server_url_primary],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('server_url_fallback', ?1)",
                params![settings.server_url_fallback],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('server_url', ?1)",
                params![settings.server_url_primary],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('api_key', ?1)",
                params![settings.api_key],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('shortcut_toggle_popup', ?1)",
                params![settings.shortcut_toggle_popup],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('shortcut_starred_popup', ?1)",
                params![settings.shortcut_starred_popup],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('shortcut_paste_plaintext', ?1)",
                params![settings.shortcut_paste_plaintext],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('shizuku_clipboard_enabled', ?1)",
                params![if settings.shizuku_clipboard_enabled { "1" } else { "0" }],
            )?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                db.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = db.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Returns the persisted pull watermark as `(updated_at, id)`.
    ///
    /// The watermark is the newest `(updated_at, id)` we have fully pulled from
    /// the server. Storing both halves (rather than just an id) lets the pull
    /// loop stop at a stable position even when an entry's `updated_at` changes
    /// (e.g. it was re-copied or re-starred and moved back to the top).
    pub fn get_sync_watermark(&self) -> Option<(String, String)> {
        let db = self.db.lock().unwrap();
        let updated_at = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'sync_watermark_updated_at'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .filter(|s| !s.is_empty())?;
        let id = db
            .query_row(
                "SELECT value FROM settings WHERE key = 'sync_watermark_id'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .filter(|s| !s.is_empty())?;
        Some((updated_at, id))
    }

    pub fn save_sync_watermark(&self, updated_at: &str, id: &str) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('sync_watermark_updated_at', ?1)",
            params![updated_at],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('sync_watermark_id', ?1)",
            params![id],
        )?;
        Ok(())
    }

    pub fn clear_sync_watermark(&self) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM settings WHERE key IN ('sync_watermark_updated_at', 'sync_watermark_id', 'sync_last_seen_server_id')",
            [],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_storage() -> (tempfile::TempDir, LocalStorage) {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(dir.path()).unwrap();
        (dir, storage)
    }

    /// Parse an RFC3339 timestamp for use in a RemoteEntryIdentity.
    fn ts(value: &str) -> chrono::DateTime<Utc> {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn text_flavors(text: &str) -> ClipboardFlavors {
        ClipboardFlavors {
            text_plain: Some(text.to_string()),
            ..ClipboardFlavors::default()
        }
    }

    #[test]
    fn a_push_acknowledgement_only_applies_to_the_state_that_was_pushed() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("starred twice");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();

        // The first push is still in flight when the user toggles again.
        let pushed = storage.get_entry(&entry.id).unwrap().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        storage.toggle_star(&entry.id).unwrap();

        assert!(!storage
            .mark_synced_if_unchanged(&entry.id, pushed.updated_at)
            .unwrap());
        assert_eq!(storage.get_unsynced_entries().unwrap().len(), 1);

        let latest = storage.get_entry(&entry.id).unwrap().unwrap();
        assert!(storage
            .mark_synced_if_unchanged(&entry.id, latest.updated_at)
            .unwrap());
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
    }

    #[test]
    fn an_unparsable_timestamp_is_reported_not_silently_requeued() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("odd timestamp");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();
        storage
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET updated_at = 'not a timestamp' WHERE id = ?1",
                params![entry.id],
            )
            .unwrap();

        assert!(storage
            .mark_synced_if_unchanged(&entry.id, entry.updated_at)
            .is_err());
    }

    #[test]
    fn a_push_acknowledgement_for_a_deleted_entry_is_ignored() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("deleted mid-push");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();
        storage.delete_entry(&entry.id).unwrap();

        assert!(!storage
            .mark_synced_if_unchanged(&entry.id, entry.updated_at)
            .unwrap());
    }

    #[test]
    fn insert_remote_entry_creates_a_synced_row() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("from another device");
        let hash = flavors.payload_hash(ContentType::Text, None);

        let inserted = storage
            .insert_remote_entry(
                RemoteEntryIdentity {
                    id: "01JQZ0R0000000000000000001",
                    created_at: ts("2026-07-01T10:00:00Z"),
                    updated_at: ts("2026-07-01T10:00:00Z"),
                },
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                false,
            )
            .unwrap();
        assert!(inserted);

        // A pulled entry must not be queued for push-back to the server.
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
        assert!(storage.has_content_hash(&hash).unwrap());
    }

    #[test]
    fn insert_remote_entry_applies_starred_in_the_same_transaction() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("starred elsewhere");
        let hash = flavors.payload_hash(ContentType::Text, None);

        assert!(storage
            .insert_remote_entry(
                RemoteEntryIdentity {
                    id: "01JQZ0R0000000000000000002",
                    created_at: ts("2026-07-01T10:00:00Z"),
                    updated_at: ts("2026-07-01T10:00:00Z"),
                },
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                true,
            )
            .unwrap());

        let entries = storage.get_entries(10, 0, true, None).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].starred);
    }

    #[test]
    fn insert_remote_entry_is_idempotent_for_known_content() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("seen before");
        let hash = flavors.payload_hash(ContentType::Text, None);

        let identity = RemoteEntryIdentity {
            id: "01JQZ0R0000000000000000003",
            created_at: ts("2026-07-01T10:00:00Z"),
            updated_at: ts("2026-07-01T10:00:00Z"),
        };
        assert!(storage
            .insert_remote_entry(
                identity,
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                false
            )
            .unwrap());
        // Re-ingesting the same payload must not create a second row, so a
        // restarted or retried pull is safe to replay.
        assert!(!storage
            .insert_remote_entry(
                identity,
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                false
            )
            .unwrap());

        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 1);
    }

    #[test]
    fn insert_remote_entry_does_not_clobber_unpushed_local_state() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("captured locally");
        let hash = flavors.payload_hash(ContentType::Text, None);

        let local = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .expect("local capture inserts a row");
        storage.toggle_star(&local.id).unwrap();

        // The server still has this entry unstarred. Ingesting it must leave the
        // pending local star alone; push reconciles it later.
        assert!(!storage
            .insert_remote_entry(
                RemoteEntryIdentity {
                    id: "01JQZ0R0000000000000000004",
                    created_at: ts("2026-07-01T10:00:00Z"),
                    updated_at: ts("2026-07-01T10:00:00Z"),
                },
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                false,
            )
            .unwrap());
        assert!(!storage
            .apply_remote_star_state_by_content_hash(&hash, false)
            .unwrap());

        let entry = storage.get_entry(&local.id).unwrap().unwrap();
        assert!(entry.starred);
    }

    #[test]
    fn insert_remote_entry_preserves_server_id_and_timestamps() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("copied last week");
        let hash = flavors.payload_hash(ContentType::Text, None);

        assert!(storage
            .insert_remote_entry(
                RemoteEntryIdentity {
                    id: "01JQZ0R0000000000000000010",
                    created_at: ts("2026-07-01T09:00:00Z"),
                    updated_at: ts("2026-07-02T11:30:00Z"),
                },
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                false,
            )
            .unwrap());

        // An entry must be the same entry on every device, and must keep the
        // time it was actually copied rather than the time it was pulled.
        let entry = storage
            .get_entry("01JQZ0R0000000000000000010")
            .unwrap()
            .expect("row is stored under the server id");
        assert_eq!(entry.created_at, ts("2026-07-01T09:00:00Z"));
        assert_eq!(entry.updated_at, ts("2026-07-02T11:30:00Z"));
    }

    #[test]
    fn pulled_entries_keep_server_chronology() {
        let (_dir, storage) = temp_storage();

        // The server returns newest-first, so the pull loop ingests in that
        // order. Previously each insert stamped `now`, which meant the oldest
        // entry was written last and sorted to the top — a fresh install showed
        // its history reversed.
        let page = [
            (
                "01JQZ0R0000000000000000030",
                "newest",
                "2026-07-03T12:00:00Z",
            ),
            (
                "01JQZ0R0000000000000000020",
                "middle",
                "2026-07-02T12:00:00Z",
            ),
            (
                "01JQZ0R0000000000000000010",
                "oldest",
                "2026-07-01T12:00:00Z",
            ),
        ];

        for (id, text, at) in page {
            let flavors = text_flavors(text);
            let hash = flavors.payload_hash(ContentType::Text, None);
            assert!(storage
                .insert_remote_entry(
                    RemoteEntryIdentity {
                        id,
                        created_at: ts(at),
                        updated_at: ts(at),
                    },
                    ContentType::Text,
                    &flavors,
                    None,
                    &hash,
                    None,
                    false,
                )
                .unwrap());
        }

        let listed = storage.get_entries(10, 0, false, None).unwrap();
        let order: Vec<String> = listed
            .iter()
            .map(|e| e.best_plain_text().unwrap_or_default())
            .collect();
        assert_eq!(order, ["newest", "middle", "oldest"]);

        // "Paste most recent" must pick the genuinely newest entry.
        let most_recent = storage.get_most_recent_entry().unwrap().unwrap();
        assert_eq!(most_recent.best_plain_text().as_deref(), Some("newest"));
    }

    #[test]
    fn re_pulling_the_same_server_row_is_a_no_op() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("pulled twice");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let identity = RemoteEntryIdentity {
            id: "01JQZ0R0000000000000000040",
            created_at: ts("2026-07-01T09:00:00Z"),
            updated_at: ts("2026-07-01T09:00:00Z"),
        };

        assert!(storage
            .insert_remote_entry(
                identity,
                ContentType::Text,
                &flavors,
                None,
                &hash,
                None,
                false
            )
            .unwrap());

        // Same id, different payload: the primary key must not collide-and-fail.
        let other = text_flavors("different payload");
        let other_hash = other.payload_hash(ContentType::Text, None);
        assert!(!storage
            .insert_remote_entry(
                identity,
                ContentType::Text,
                &other,
                None,
                &other_hash,
                None,
                false
            )
            .unwrap());
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 1);
    }

    #[test]
    fn rejected_remote_identity_does_not_leave_a_blob() {
        let (dir, storage) = temp_storage();
        let flavors = text_flavors("existing identity");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();
        let bytes = b"different payload for an existing identity";
        let blob_hash = copywraith_core::content::hash_bytes(bytes);

        // A rejected payload must not persist outside the database's lifecycle.
        assert!(!storage
            .insert_remote_entry(
                RemoteEntryIdentity {
                    id: &entry.id,
                    created_at: entry.created_at,
                    updated_at: entry.updated_at,
                },
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(bytes),
                &blob_hash,
                None,
                false,
            )
            .unwrap());
        assert!(!dir.path().join("blobs").join(blob_hash).exists());
    }

    #[test]
    fn insert_remote_entry_stores_blob_bytes_once() {
        let (dir, storage) = temp_storage();
        let bytes = b"\x89PNG\r\n\x1a\n fake image payload";
        let hash = copywraith_core::content::hash_bytes(bytes);

        assert!(storage
            .insert_remote_entry(
                RemoteEntryIdentity {
                    id: "01JQZ0R0000000000000000005",
                    created_at: ts("2026-07-01T10:00:00Z"),
                    updated_at: ts("2026-07-01T10:00:00Z"),
                },
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(bytes),
                &hash,
                None,
                false,
            )
            .unwrap());

        assert_eq!(
            storage.get_blob(&hash).unwrap().as_deref(),
            Some(&bytes[..])
        );
        assert!(dir.path().join("blobs").join(&hash).exists());
    }

    #[test]
    fn delete_moves_to_graveyard_and_restore_brings_it_back() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("restore this clip");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, Some("Notes"))
            .unwrap()
            .unwrap();
        storage.toggle_star(&entry.id).unwrap();
        let before_delete = storage.get_entry(&entry.id).unwrap().unwrap();

        assert!(storage.delete_entry(&entry.id).unwrap());
        assert!(!storage.delete_entry(&entry.id).unwrap());
        assert!(storage.get_entry(&entry.id).unwrap().is_none());
        assert!(storage.get_entries(10, 0, false, None).unwrap().is_empty());
        assert!(storage.get_entries(10, 0, true, None).unwrap().is_empty());
        assert!(storage.get_most_recent_entry().unwrap().is_none());
        assert!(storage.get_unsynced_entries().unwrap().is_empty());

        let deleted = storage.get_deleted_entries(10).unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].entry.id, entry.id);
        assert!(deleted[0].entry.starred);
        assert_eq!(deleted[0].entry.source_app.as_deref(), Some("Notes"));

        assert!(storage.restore_entry(&entry.id).unwrap());
        assert!(!storage.restore_entry(&entry.id).unwrap());
        assert!(storage.get_deleted_entries(10).unwrap().is_empty());

        let restored = storage.get_entry(&entry.id).unwrap().unwrap();
        assert!(restored.starred);
        assert_eq!(restored.created_at, before_delete.created_at);
        assert_eq!(restored.updated_at, before_delete.updated_at);
        assert_eq!(storage.get_entries(10, 0, true, None).unwrap().len(), 1);
    }

    #[test]
    fn deleting_and_restoring_an_image_keeps_its_blob() {
        let (dir, storage) = temp_storage();
        let bytes = b"\x89PNG\r\n\x1a\n image waiting in graveyard";
        let hash = copywraith_core::content::hash_bytes(bytes);
        let entry = storage
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(bytes),
                &hash,
                None,
            )
            .unwrap()
            .unwrap();

        assert!(storage.delete_entry(&entry.id).unwrap());
        assert_eq!(
            storage.get_blob(&hash).unwrap().as_deref(),
            Some(&bytes[..])
        );
        assert!(dir.path().join("blobs").join(&hash).exists());

        assert!(storage.restore_entry(&entry.id).unwrap());
        assert_eq!(
            storage.get_blob(&hash).unwrap().as_deref(),
            Some(&bytes[..])
        );
        assert_eq!(
            storage.get_entry(&entry.id).unwrap().unwrap().blob_size,
            Some(bytes.len() as u64)
        );
    }

    #[test]
    fn recopying_a_deleted_entry_revives_it_preserving_star() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("copy, delete, copy again");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();
        storage.toggle_star(&entry.id).unwrap();
        let before = storage.get_entry(&entry.id).unwrap().unwrap();
        assert!(storage.delete_entry(&entry.id).unwrap());

        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .is_none());

        assert!(storage.get_deleted_entries(10).unwrap().is_empty());
        let revived = storage.get_entry(&entry.id).unwrap().unwrap();
        assert!(revived.starred);
        assert!(revived.updated_at > before.updated_at);
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 1);
    }

    #[test]
    fn purge_removes_old_graveyard_rows_and_only_unreferenced_blobs() {
        let (dir, storage) = temp_storage();
        let bytes = b"shared file payload";
        let blob_hash = copywraith_core::content::hash_bytes(bytes);

        let flavors_a = ClipboardFlavors {
            file_list: Some(vec!["a.bin".into()]),
            ..Default::default()
        };
        let hash_a = flavors_a.payload_hash(ContentType::File, Some(&blob_hash));
        let entry_a = storage
            .insert_entry(ContentType::File, &flavors_a, Some(bytes), &hash_a, None)
            .unwrap()
            .unwrap();

        let flavors_b = ClipboardFlavors {
            file_list: Some(vec!["b.bin".into()]),
            ..Default::default()
        };
        let hash_b = flavors_b.payload_hash(ContentType::File, Some(&blob_hash));
        let entry_b = storage
            .insert_entry(ContentType::File, &flavors_b, Some(bytes), &hash_b, None)
            .unwrap()
            .unwrap();

        assert!(storage.delete_entry(&entry_a.id).unwrap());
        assert!(storage.delete_entry(&entry_b.id).unwrap());
        {
            let db = storage.db.lock().unwrap();
            db.execute(
                "UPDATE entries SET deleted_at = ?1 WHERE id = ?2",
                params!["2000-01-01T00:00:00+00:00", entry_a.id],
            )
            .unwrap();
            db.execute(
                "UPDATE entries SET deleted_at = ?1 WHERE id = ?2",
                params!["2999-01-01T00:00:00+00:00", entry_b.id],
            )
            .unwrap();
        }

        assert_eq!(
            storage
                .purge_graveyard_before(ts("2026-01-01T00:00:00Z"))
                .unwrap(),
            1
        );
        let remaining = storage.get_deleted_entries(10).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].entry.id, entry_b.id);
        // The surviving graveyard row still references the blob.
        assert_eq!(
            storage.get_blob(&blob_hash).unwrap().as_deref(),
            Some(&bytes[..])
        );
        assert!(dir.path().join("blobs").join(&blob_hash).exists());

        assert_eq!(
            storage
                .purge_graveyard_before(ts("3000-01-01T00:00:00Z"))
                .unwrap(),
            1
        );
        assert!(storage.get_deleted_entries(10).unwrap().is_empty());
        assert!(storage.get_blob(&blob_hash).unwrap().is_none());
        assert!(!dir.path().join("blobs").join(&blob_hash).exists());
    }

    #[test]
    fn expired_graveyard_rows_are_purged_when_storage_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let storage = LocalStorage::new(dir.path()).unwrap();
            let flavors = text_flavors("old grave");
            let hash = flavors.payload_hash(ContentType::Text, None);
            let entry = storage
                .insert_entry(ContentType::Text, &flavors, None, &hash, None)
                .unwrap()
                .unwrap();
            assert!(storage.delete_entry(&entry.id).unwrap());
            storage
                .db
                .lock()
                .unwrap()
                .execute(
                    "UPDATE entries SET deleted_at = ?1 WHERE id = ?2",
                    params!["2000-01-01T00:00:00+00:00", entry.id],
                )
                .unwrap();
            entry.id
        };

        let storage = LocalStorage::new(dir.path()).unwrap();
        assert!(storage.get_deleted_entries(10).unwrap().is_empty());
        assert!(storage.get_entry(&id).unwrap().is_none());
        let count: i64 = storage
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn expired_graveyard_rows_are_never_listed_or_restored() {
        let (_dir, storage) = temp_storage();
        let old = {
            let flavors = text_flavors("too old to restore");
            let hash = flavors.payload_hash(ContentType::Text, None);
            storage
                .insert_entry(ContentType::Text, &flavors, None, &hash, None)
                .unwrap()
                .unwrap()
        };
        let fresh = {
            let flavors = text_flavors("still restorable");
            let hash = flavors.payload_hash(ContentType::Text, None);
            storage
                .insert_entry(ContentType::Text, &flavors, None, &hash, None)
                .unwrap()
                .unwrap()
        };
        let now = ts("2026-06-01T12:00:00Z");
        let old_deleted = ts("2026-06-01T11:00:00Z") - chrono::Duration::hours(25);
        let fresh_deleted = ts("2026-06-01T11:00:00Z");
        {
            let db = storage.db.lock().unwrap();
            db.execute(
                "UPDATE entries SET deleted_at = ?1 WHERE id = ?2",
                params![old_deleted.to_rfc3339(), old.id],
            )
            .unwrap();
            db.execute(
                "UPDATE entries SET deleted_at = ?1 WHERE id = ?2",
                params![fresh_deleted.to_rfc3339(), fresh.id],
            )
            .unwrap();
        }

        // Restoring an already expired row must fail even before any purge.
        assert!(!storage.restore_entry_at(&old.id, now).unwrap());
        assert!(storage.get_entry(&old.id).unwrap().is_none());

        let listed = storage.get_deleted_entries_at(10, now).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].entry.id, fresh.id);
        assert!(storage.restore_entry_at(&fresh.id, now).unwrap());
        assert!(storage.get_entry(&fresh.id).unwrap().is_some());
    }

    #[test]
    fn delete_entry_purges_expired_graveyard_rows_and_blobs() {
        let (dir, storage) = temp_storage();
        let bytes = b"\x89PNG\r\n\x1a\n expired password screenshot";
        let hash = copywraith_core::content::hash_bytes(bytes);
        let old = storage
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(bytes),
                &hash,
                None,
            )
            .unwrap()
            .unwrap();
        let other_flavors = text_flavors("newer clip");
        let other_hash = other_flavors.payload_hash(ContentType::Text, None);
        let other = storage
            .insert_entry(ContentType::Text, &other_flavors, None, &other_hash, None)
            .unwrap()
            .unwrap();

        assert!(storage
            .delete_entry_at(&old.id, ts("2026-01-01T00:00:00Z"))
            .unwrap());
        assert!(dir.path().join("blobs").join(&hash).exists());

        assert!(storage
            .delete_entry_at(&other.id, ts("2026-06-01T12:00:00Z"))
            .unwrap());
        assert!(storage.get_entry(&old.id).unwrap().is_none());
        assert!(!dir.path().join("blobs").join(&hash).exists());
        let listed = storage
            .get_deleted_entries_at(10, ts("2026-06-01T12:00:00Z"))
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].entry.id, other.id);
    }

    #[test]
    fn delete_now_and_empty_graveyard_remove_rows_and_blobs_for_good() {
        let (dir, storage) = temp_storage();
        let now = ts("2026-06-01T12:00:00Z");
        let deleted_at = ts("2026-06-01T11:00:00Z");

        let make_image = |bytes: &[u8]| {
            let hash = copywraith_core::content::hash_bytes(bytes);
            storage
                .insert_entry(
                    ContentType::Image,
                    &ClipboardFlavors::default(),
                    Some(bytes),
                    &hash,
                    None,
                )
                .unwrap()
                .unwrap()
        };
        let bytes_a = b"first image bytes";
        let bytes_b = b"second image bytes";
        let hash_a = copywraith_core::content::hash_bytes(bytes_a);
        let hash_b = copywraith_core::content::hash_bytes(bytes_b);
        let entry_a = make_image(bytes_a);
        let entry_b = make_image(bytes_b);
        let active = {
            let flavors = text_flavors("still active");
            let hash = flavors.payload_hash(ContentType::Text, None);
            storage
                .insert_entry(ContentType::Text, &flavors, None, &hash, None)
                .unwrap()
                .unwrap()
        };

        // Delete now must not remove an active row.
        assert!(!storage.delete_entry_permanently(&active.id).unwrap());
        assert!(storage.get_entry(&active.id).unwrap().is_some());

        storage.delete_entry_at(&entry_a.id, deleted_at).unwrap();
        storage.delete_entry_at(&entry_b.id, deleted_at).unwrap();
        assert!(dir.path().join("blobs").join(&hash_a).exists());

        assert!(storage.delete_entry_permanently(&entry_a.id).unwrap());
        assert!(!dir.path().join("blobs").join(&hash_a).exists());
        assert!(dir.path().join("blobs").join(&hash_b).exists());
        assert_eq!(storage.get_deleted_entries_at(10, now).unwrap().len(), 1);

        assert_eq!(storage.empty_graveyard().unwrap(), 1);
        assert!(storage.get_deleted_entries_at(10, now).unwrap().is_empty());
        assert!(!dir.path().join("blobs").join(&hash_b).exists());
        assert!(storage.get_entry(&active.id).unwrap().is_some());
    }

    #[test]
    fn remote_newer_revives_deleted_row_and_older_leaves_it_in_graveyard() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("copied on the phone");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();
        storage
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET updated_at = ?1, created_at = ?1 WHERE id = ?2",
                params!["2026-06-01T10:00:00+00:00", entry.id],
            )
            .unwrap();
        storage
            .delete_entry_at(&entry.id, ts("2026-06-01T11:00:00Z"))
            .unwrap();

        // An older remote copy (e.g. after a cursor reset) must not resurrect.
        assert!(matches!(
            storage
                .reconcile_remote_entry_by_content_hash(&hash, ts("2026-06-01T10:30:00Z"), true,)
                .unwrap(),
            RemoteReconcile::Existing
        ));
        // Exactly the margin is still within clock skew, not newer.
        assert!(matches!(
            storage
                .reconcile_remote_entry_by_content_hash(&hash, ts("2026-06-01T11:02:00Z"), true,)
                .unwrap(),
            RemoteReconcile::Existing
        ));
        assert!(storage.get_entry(&entry.id).unwrap().is_none());
        let listed = storage
            .get_deleted_entries_at(10, ts("2026-06-01T12:00:00Z"))
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].entry.starred);

        // One second beyond the margin counts as a newer remote copy.
        assert!(matches!(
            storage
                .reconcile_remote_entry_by_content_hash(&hash, ts("2026-06-01T11:02:01Z"), true,)
                .unwrap(),
            RemoteReconcile::Revived
        ));
        let revived = storage.get_entry(&entry.id).unwrap().unwrap();
        assert_eq!(revived.updated_at, ts("2026-06-01T11:02:01Z"));
        assert!(revived.starred);
        assert!(storage
            .get_deleted_entries_at(10, ts("2026-06-01T12:00:00Z"))
            .unwrap()
            .is_empty());
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
    }
}
