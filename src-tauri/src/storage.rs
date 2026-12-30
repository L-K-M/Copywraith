use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::Mutex;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::Utc;
use copywraith_core::models::{ClipboardEntry, ClipboardFlavors, ContentType};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use crate::models::{HistoryImportResult, Settings};

const ENTRY_SELECT_COLUMNS: &str =
    "id, content_type, text_content, text_plain, text_html, text_rtf, blob_hash, blob_size, source_app, starred, sensitive, created_at, updated_at";

const HISTORY_EXPORT_FORMAT: &str = "copywraith-local-history";
const HISTORY_EXPORT_VERSION: u32 = 1;
const HISTORY_EXPORT_PAGE_SIZE: usize = 200;
const HISTORY_IMPORT_BATCH_SIZE: usize = 100;

/// The `synced` value of an imported clip: nothing to send. A push carries the
/// clip's star and the server dates it now, so sending an old backup would take
/// away stars that were set after it was made and move its clips to the top of
/// the list on every other device. A clip that is starred here is sent as usual.
const IMPORTED_SYNCED: i32 = 1;

/// Own record types for the on-disk format. They are intentionally separate
/// from `ClipboardEntry` so adding fields to the model later cannot change an
/// older backup's checksum or make it unreadable. Unknown fields are ignored
/// and missing optional fields default.
#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(default)]
struct ExportHeaderRecord {
    #[serde(rename = "type")]
    record_type: String,
    format: String,
    version: u32,
    exported_at: String,
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(default)]
struct ExportBlobRecord {
    #[serde(rename = "type")]
    record_type: String,
    hash: String,
    data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct ExportEntryRecord {
    #[serde(rename = "type")]
    record_type: String,
    id: String,
    content_type: String,
    text_content: Option<String>,
    text_plain: Option<String>,
    text_html: Option<String>,
    text_rtf: Option<String>,
    file_list: Option<Vec<String>>,
    blob_hash: Option<String>,
    blob_size: Option<u64>,
    source_app: Option<String>,
    starred: bool,
    sensitive: bool,
    local_only: bool,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(default)]
struct ExportFooterRecord {
    #[serde(rename = "type")]
    record_type: String,
    entries: u32,
    blobs: u32,
    left_out_missing: u32,
    sha256: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RecordKind {
    #[serde(rename = "type")]
    record_type: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryExportSummary {
    pub entries: u32,
    pub blobs: u32,
    pub left_out_missing: u32,
    pub bytes: u64,
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{:02x}", byte);
    }
    out
}

fn export_entry_record(entry: ClipboardEntry, local_only: bool) -> ExportEntryRecord {
    let content_type = entry.content_type;
    let resolved = entry
        .flavors
        .clone()
        .merge_legacy(content_type, entry.text_content.as_deref());
    // The entry comes from row_to_entry, which has checked the text already.
    let sensitive = entry.sensitive;
    ExportEntryRecord {
        record_type: "entry".to_string(),
        id: entry.id,
        content_type: content_type.as_str().to_string(),
        text_content: entry.text_content,
        text_plain: resolved.text_plain,
        text_html: resolved.text_html,
        text_rtf: resolved.text_rtf,
        file_list: resolved.file_list,
        blob_hash: entry.blob_hash,
        blob_size: entry.blob_size,
        source_app: entry.source_app,
        starred: entry.starred,
        sensitive,
        local_only,
        created_at: entry.created_at.to_rfc3339(),
        updated_at: entry.updated_at.to_rfc3339(),
    }
}

fn validate_export_entry(
    entry: &ExportEntryRecord,
    blobs: &HashMap<String, u64>,
) -> anyhow::Result<()> {
    if entry.record_type != "entry" {
        anyhow::bail!("Unexpected record type for a history clip");
    }
    if entry.id.is_empty() || entry.id.parse::<Ulid>().is_err() {
        anyhow::bail!("History export contains an invalid clip id");
    }
    entry.content_type.parse::<ContentType>().map_err(|error| {
        anyhow::anyhow!("Export clip {} has an invalid type: {}", entry.id, error)
    })?;
    chrono::DateTime::parse_from_rfc3339(&entry.created_at).map_err(|error| {
        anyhow::anyhow!(
            "Export clip {} has an invalid created time: {}",
            entry.id,
            error
        )
    })?;
    chrono::DateTime::parse_from_rfc3339(&entry.updated_at).map_err(|error| {
        anyhow::anyhow!(
            "Export clip {} has an invalid updated time: {}",
            entry.id,
            error
        )
    })?;
    if let Some(hash) = &entry.blob_hash {
        let Some(&size) = blobs.get(hash) else {
            anyhow::bail!(
                "Export clip {} references a missing picture or file {}",
                entry.id,
                hash
            );
        };
        if let Some(expected) = entry.blob_size {
            if expected != size {
                anyhow::bail!(
                    "Export picture or file {} does not match the stored size for clip {}",
                    hash,
                    entry.id
                );
            }
        }
    }
    Ok(())
}

fn write_export_line<W: Write, T: Serialize>(
    writer: &mut W,
    hasher: &mut Sha256,
    record: &T,
) -> anyhow::Result<u64> {
    let mut line = serde_json::to_string(record)?;
    line.push('\n');
    let bytes = line.as_bytes();
    writer.write_all(bytes)?;
    hasher.update(bytes);
    Ok(bytes.len() as u64)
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

        backfill_flavor_columns(&conn)?;

        Ok(Self {
            db: Mutex::new(conn),
            blob_dir,
        })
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
            db.execute(
                "UPDATE entries SET updated_at = ?1 WHERE id = ?2",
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

        let mut conditions = Vec::new();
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
                &format!("SELECT {} FROM entries WHERE id = ?1", ENTRY_SELECT_COLUMNS),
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

    pub fn delete_entry(&self, id: &str) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();

        // Read blob_hash before deleting so we can clean up the file
        let blob_hash: Option<String> = db
            .query_row(
                "SELECT blob_hash FROM entries WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();

        let rows = db.execute("DELETE FROM entries WHERE id = ?1", params![id])?;

        // Remove blob file if no other entry references the same hash
        if rows > 0 {
            if let Some(ref hash) = blob_hash {
                let count: i64 = db.query_row(
                    "SELECT COUNT(*) FROM entries WHERE blob_hash = ?1",
                    params![hash],
                    |row| row.get(0),
                )?;
                if count == 0 {
                    let blob_path = self.blob_dir.join(hash);
                    let _ = std::fs::remove_file(blob_path);
                }
            }
        }

        Ok(rows > 0)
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

    /// Write a line-oriented history export through `writer`.
    ///
    /// Line 1 is the header, then picture/file records appear immediately
    /// before the first clip that uses them, and the last line holds counts
    /// and the SHA-256 of all bytes before it. Clips whose picture/file is
    /// missing or damaged are left out and counted instead of blocking the
    /// backup. Clips marked sensitive are left out unless requested, and
    /// graveyard rows are always skipped.
    pub fn export_history_to_writer<W: Write>(
        &self,
        mut writer: W,
        include_sensitive: bool,
    ) -> anyhow::Result<HistoryExportSummary> {
        let mut hasher = Sha256::new();
        let mut bytes_written = 0u64;
        let header = ExportHeaderRecord {
            record_type: "header".to_string(),
            format: HISTORY_EXPORT_FORMAT.to_string(),
            version: HISTORY_EXPORT_VERSION,
            exported_at: Utc::now().to_rfc3339(),
        };
        bytes_written += write_export_line(&mut writer, &mut hasher, &header)?;

        let mut entries_written = 0u32;
        let mut blobs_written = 0u32;
        let mut left_out_missing = 0u32;
        let mut written_blobs: HashSet<String> = HashSet::new();
        let mut last_rowid = i64::MIN;

        loop {
            let page: Vec<(i64, ExportEntryRecord)> = {
                let db = self.db.lock().unwrap();
                let active_filter = if has_entries_column(&db, "deleted_at") {
                    " AND deleted_at IS NULL"
                } else {
                    ""
                };
                let local_only_expr = if has_entries_column(&db, "local_only") {
                    "local_only"
                } else {
                    "0"
                };
                let sql = format!(
                    "SELECT {}, {} AS export_local_only, rowid AS export_rowid FROM entries
                     WHERE rowid > ?1{} ORDER BY rowid ASC LIMIT ?2",
                    ENTRY_SELECT_COLUMNS, local_only_expr, active_filter
                );
                let mut stmt = db.prepare(&sql)?;
                let rows = stmt.query_map(
                    params![last_rowid, HISTORY_EXPORT_PAGE_SIZE as i64],
                    |row| {
                        let entry = row_to_entry(row)?;
                        // By name, because the shared column list can grow. A
                        // wrong rowid here would never reach the last page.
                        let local_only =
                            row.get::<_, Option<i32>>("export_local_only")?.unwrap_or(0) != 0;
                        let rowid = row.get::<_, i64>("export_rowid")?;
                        Ok((rowid, entry, local_only))
                    },
                )?;
                let mut page = Vec::new();
                for row in rows {
                    let (rowid, entry, local_only) = row?;
                    page.push((rowid, export_entry_record(entry, local_only)));
                }
                page
            };
            if page.is_empty() {
                break;
            }

            for (rowid, record) in page {
                last_rowid = rowid;
                if !include_sensitive && record.sensitive {
                    continue;
                }
                if let Some(hash) = record.blob_hash.as_deref() {
                    if !written_blobs.contains(hash) {
                        if !copywraith_core::content::is_valid_hash(hash) {
                            left_out_missing += 1;
                            continue;
                        }
                        let path = self.blob_dir.join(hash);
                        let data = match std::fs::read(&path) {
                            Ok(data) => data,
                            Err(_) => {
                                left_out_missing += 1;
                                continue;
                            }
                        };
                        if copywraith_core::content::hash_bytes(&data) != hash {
                            left_out_missing += 1;
                            continue;
                        }
                        let blob_record = ExportBlobRecord {
                            record_type: "blob".to_string(),
                            hash: hash.to_string(),
                            data: BASE64.encode(&data),
                        };
                        bytes_written += write_export_line(&mut writer, &mut hasher, &blob_record)?;
                        written_blobs.insert(hash.to_string());
                        blobs_written += 1;
                    }
                }
                bytes_written += write_export_line(&mut writer, &mut hasher, &record)?;
                entries_written += 1;
            }
        }

        let digest = hasher.finalize();
        let footer = ExportFooterRecord {
            record_type: "end".to_string(),
            entries: entries_written,
            blobs: blobs_written,
            left_out_missing,
            sha256: hex_digest(&digest),
        };
        let mut footer_line = serde_json::to_string(&footer)?;
        footer_line.push('\n');
        writer.write_all(footer_line.as_bytes())?;
        bytes_written += footer_line.len() as u64;
        writer.flush()?;

        Ok(HistoryExportSummary {
            entries: entries_written,
            blobs: blobs_written,
            left_out_missing,
            bytes: bytes_written,
        })
    }

    /// Import a line-oriented history export in two streaming passes: the
    /// first verifies format, checksum, counts, ids and pictures/files, and the
    /// second writes files and inserts rows in small batches. Existing rows
    /// with the same id or content hash are skipped. Synced flags are kept only
    /// when the file names the same server id as this device.
    pub fn import_history_file(&self, path: &Path) -> anyhow::Result<HistoryImportResult> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        let mut hasher = Sha256::new();
        let mut header: Option<ExportHeaderRecord> = None;
        let mut footer: Option<ExportFooterRecord> = None;
        let mut seen_blobs: HashMap<String, u64> = HashMap::new();
        let mut entry_count = 0u32;
        let mut blob_count = 0u32;
        let mut line_index = 0usize;

        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            line_index += 1;
            let kind: RecordKind = serde_json::from_slice(&line).map_err(|error| {
                anyhow::anyhow!(
                    "History export line {} is not valid JSON: {}",
                    line_index,
                    error
                )
            })?;
            if kind.record_type == "end" {
                if footer.is_some() {
                    anyhow::bail!("History export has more than one end line");
                }
                footer = Some(serde_json::from_slice::<ExportFooterRecord>(&line).map_err(
                    |error| anyhow::anyhow!("History export end line is unreadable: {}", error),
                )?);
                break;
            }

            hasher.update(&line);
            match kind.record_type.as_str() {
                "header" => {
                    if line_index != 1 || header.is_some() {
                        anyhow::bail!("The history export header must be the first line");
                    }
                    let parsed: ExportHeaderRecord =
                        serde_json::from_slice(&line).map_err(|error| {
                            anyhow::anyhow!("History export header is unreadable: {}", error)
                        })?;
                    if parsed.format != HISTORY_EXPORT_FORMAT {
                        anyhow::bail!("Not a Copywraith history export");
                    }
                    if parsed.version != HISTORY_EXPORT_VERSION {
                        anyhow::bail!(
                            "Unsupported history export version {}; this version reads version {}",
                            parsed.version,
                            HISTORY_EXPORT_VERSION
                        );
                    }
                    header = Some(parsed);
                }
                "blob" => {
                    if header.is_none() {
                        anyhow::bail!("History export has no header");
                    }
                    let parsed: ExportBlobRecord =
                        serde_json::from_slice(&line).map_err(|error| {
                            anyhow::anyhow!(
                                "History export picture or file line is unreadable: {}",
                                error
                            )
                        })?;
                    if !copywraith_core::content::is_valid_hash(&parsed.hash) {
                        anyhow::bail!(
                            "The export contains an invalid picture or file hash {}",
                            parsed.hash
                        );
                    }
                    if seen_blobs.contains_key(&parsed.hash) {
                        anyhow::bail!(
                            "The export contains a duplicate picture or file {}",
                            parsed.hash
                        );
                    }
                    let bytes = BASE64.decode(&parsed.data).map_err(|error| {
                        anyhow::anyhow!(
                            "Export picture or file {} is not valid base64: {}",
                            parsed.hash,
                            error
                        )
                    })?;
                    if copywraith_core::content::hash_bytes(&bytes) != parsed.hash {
                        anyhow::bail!(
                            "Export picture or file {} does not match its hash",
                            parsed.hash
                        );
                    }
                    seen_blobs.insert(parsed.hash, bytes.len() as u64);
                    blob_count += 1;
                }
                "entry" => {
                    if header.is_none() {
                        anyhow::bail!("History export has no header");
                    }
                    let parsed: ExportEntryRecord =
                        serde_json::from_slice(&line).map_err(|error| {
                            anyhow::anyhow!("History export clip line is unreadable: {}", error)
                        })?;
                    validate_export_entry(&parsed, &seen_blobs)?;
                    entry_count += 1;
                }
                other => {
                    anyhow::bail!("Unknown history export record type {}", other);
                }
            }
        }

        let mut trailing = [0u8; 1];
        if reader.read(&mut trailing)? != 0 {
            anyhow::bail!("Unexpected data after the history export end line");
        }
        if header.is_none() {
            anyhow::bail!("History export has no header");
        }
        let Some(footer) = footer else {
            anyhow::bail!("History export is incomplete: no end line");
        };
        let expected = hex_digest(&hasher.finalize());
        if expected != footer.sha256.to_ascii_lowercase() {
            anyhow::bail!("The export checksum does not match; the file may be damaged");
        }
        if footer.entries != entry_count {
            anyhow::bail!(
                "Export end line says {} clips but the file has {}",
                footer.entries,
                entry_count
            );
        }
        if footer.blobs != blob_count {
            anyhow::bail!(
                "Export end line says {} pictures or files but the file has {}",
                footer.blobs,
                blob_count
            );
        }

        let mut reader = BufReader::new(File::open(path)?);
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            anyhow::bail!("History export has no header");
        }
        let mut blob_sizes: HashMap<String, u64> = HashMap::new();
        let mut batch: Vec<ExportEntryRecord> = Vec::new();
        let mut imported = 0u32;
        let mut skipped = 0u32;
        let mut blobs_written = 0u32;

        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            let kind: RecordKind = serde_json::from_slice(&line)?;
            match kind.record_type.as_str() {
                "end" => break,
                "blob" => {
                    if !batch.is_empty() {
                        self.insert_import_batch(&batch, &mut imported, &mut skipped)?;
                        batch.clear();
                    }
                    let parsed: ExportBlobRecord = serde_json::from_slice(&line)?;
                    let bytes = BASE64.decode(&parsed.data).map_err(|error| {
                        anyhow::anyhow!(
                            "Export picture or file {} is not valid base64: {}",
                            parsed.hash,
                            error
                        )
                    })?;
                    if copywraith_core::content::hash_bytes(&bytes) != parsed.hash {
                        anyhow::bail!(
                            "Export picture or file {} does not match its hash",
                            parsed.hash
                        );
                    }
                    let (written_hash, _) = self.write_blob(Some(&bytes))?;
                    if written_hash.as_deref() != Some(parsed.hash.as_str()) {
                        anyhow::bail!("Picture or file hash mismatch while importing");
                    }
                    blob_sizes.insert(parsed.hash, bytes.len() as u64);
                    blobs_written += 1;
                }
                "entry" => {
                    let mut parsed: ExportEntryRecord = serde_json::from_slice(&line)?;
                    validate_export_entry(&parsed, &seen_blobs)?;
                    if parsed.blob_size.is_none() {
                        parsed.blob_size = parsed
                            .blob_hash
                            .as_ref()
                            .and_then(|hash| blob_sizes.get(hash).copied());
                    }
                    batch.push(parsed);
                    if batch.len() >= HISTORY_IMPORT_BATCH_SIZE {
                        self.insert_import_batch(&batch, &mut imported, &mut skipped)?;
                        batch.clear();
                    }
                }
                "header" => anyhow::bail!("Unexpected header line inside history export"),
                other => anyhow::bail!("Unknown history export record type {}", other),
            }
        }
        if !batch.is_empty() {
            self.insert_import_batch(&batch, &mut imported, &mut skipped)?;
        }

        Ok(HistoryImportResult {
            imported,
            skipped,
            blobs: blobs_written,
        })
    }

    fn insert_import_batch(
        &self,
        batch: &[ExportEntryRecord],
        imported: &mut u32,
        skipped: &mut u32,
    ) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let has_local_only = has_entries_column(&db, "local_only");
        let has_deleted_at = has_entries_column(&db, "deleted_at");
        let tx = db.transaction()?;
        for record in batch {
            let content_type: ContentType = record.content_type.parse().map_err(|error| {
                anyhow::anyhow!("Export clip {} has an invalid type: {}", record.id, error)
            })?;
            let flavors = ClipboardFlavors {
                text_plain: record.text_plain.clone(),
                text_html: record.text_html.clone(),
                text_rtf: record.text_rtf.clone(),
                file_list: record.file_list.clone(),
            }
            .merge_legacy(content_type, record.text_content.as_deref());
            let legacy_text_content = flavors.to_legacy_text_content(content_type);
            let search_text = flavors.best_plain_text();
            let content_hash = flavors.payload_hash(content_type, record.blob_hash.as_deref());
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM entries WHERE id = ?1 OR content_hash = ?2 LIMIT 1",
                    params![record.id, content_hash],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                // A clip resting in the graveyard is missing from the history,
                // so a backup brings it back.
                let revived = has_deleted_at
                    && tx.execute(
                        "UPDATE entries SET deleted_at = NULL
                         WHERE id = ?1 AND deleted_at IS NOT NULL",
                        params![id],
                    )? > 0;
                if revived {
                    *imported += 1;
                } else {
                    *skipped += 1;
                }
                continue;
            }
            let sensitive = record.sensitive || flavors.contains_sensitive_data();
            let created_at = chrono::DateTime::parse_from_rfc3339(&record.created_at)
                .map_err(|error| {
                    anyhow::anyhow!(
                        "Export clip {} has an invalid created time: {}",
                        record.id,
                        error
                    )
                })?
                .with_timezone(&Utc)
                .to_rfc3339();
            let updated_at = chrono::DateTime::parse_from_rfc3339(&record.updated_at)
                .map_err(|error| {
                    anyhow::anyhow!(
                        "Export clip {} has an invalid updated time: {}",
                        record.id,
                        error
                    )
                })?
                .with_timezone(&Utc)
                .to_rfc3339();
            if has_local_only {
                tx.execute(
                    "INSERT INTO entries (id, content_type, text_content, text_plain, text_html, text_rtf, search_text, blob_hash, blob_size, content_hash, source_app, starred, sensitive, synced, local_only, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                    params![
                        record.id,
                        content_type.as_str(),
                        legacy_text_content,
                        flavors.text_plain,
                        flavors.text_html,
                        flavors.text_rtf,
                        search_text,
                        record.blob_hash,
                        record.blob_size.map(|size| size as i64),
                        content_hash,
                        record.source_app,
                        record.starred as i32,
                        sensitive as i32,
                        IMPORTED_SYNCED,
                        record.local_only as i32,
                        created_at,
                        updated_at,
                    ],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO entries (id, content_type, text_content, text_plain, text_html, text_rtf, search_text, blob_hash, blob_size, content_hash, source_app, starred, sensitive, synced, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        record.id,
                        content_type.as_str(),
                        legacy_text_content,
                        flavors.text_plain,
                        flavors.text_html,
                        flavors.text_rtf,
                        search_text,
                        record.blob_hash,
                        record.blob_size.map(|size| size as i64),
                        content_hash,
                        record.source_app,
                        record.starred as i32,
                        sensitive as i32,
                        IMPORTED_SYNCED,
                        created_at,
                        updated_at,
                    ],
                )?;
            }
            *imported += 1;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_most_recent_entry(&self) -> anyhow::Result<Option<ClipboardEntry>> {
        let db = self.db.lock().unwrap();
        let entry = db
            .query_row(
                &format!(
                    "SELECT {} FROM entries ORDER BY updated_at DESC LIMIT 1",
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
            "SELECT {} FROM entries WHERE synced = 0 ORDER BY created_at ASC LIMIT 50",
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
                "SELECT updated_at FROM entries WHERE id = ?1",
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

    fn insert_text_entry(storage: &LocalStorage, text: &str) -> ClipboardEntry {
        let flavors = text_flavors(text);
        let hash = flavors.payload_hash(ContentType::Text, None);
        storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap()
    }

    fn export_file(
        source: &LocalStorage,
        include_sensitive: bool,
    ) -> (tempfile::TempDir, std::path::PathBuf, HistoryExportSummary) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.jsonl");
        let file = File::create(&path).unwrap();
        let mut writer = std::io::BufWriter::new(file);
        let summary = source
            .export_history_to_writer(&mut writer, include_sensitive)
            .unwrap();
        writer.flush().unwrap();
        drop(writer);
        (dir, path, summary)
    }

    const TEST_HEADER: &str = r#"{"type":"header","format":"copywraith-local-history","version":1,"exported_at":"2026-01-01T00:00:00Z"}"#;

    fn valid_fixture(path: &std::path::Path, body: &[String], entries: u32, blobs: u32) {
        let mut prefix = String::new();
        prefix.push_str(TEST_HEADER);
        prefix.push('\n');
        for line in body {
            prefix.push_str(line);
            prefix.push('\n');
        }
        let mut hasher = Sha256::new();
        hasher.update(prefix.as_bytes());
        let footer = serde_json::json!({
            "type": "end",
            "entries": entries,
            "blobs": blobs,
            "left_out_missing": 0,
            "sha256": hex_digest(&hasher.finalize()),
        });
        std::fs::write(
            path,
            format!("{prefix}{}\n", serde_json::to_string(&footer).unwrap()),
        )
        .unwrap();
    }

    #[test]
    fn export_import_round_trip_preserves_entries_stars_sync_and_files() {
        let (_source_dir, source) = temp_storage();
        let plain = insert_text_entry(&source, "plain note");
        source.set_starred(&plain.id, true).unwrap();
        let secret = insert_text_entry(&source, "password: invented-secret");
        assert!(secret.sensitive);
        let bytes = b"\x89PNG\r\n\x1a\n exported picture bytes";
        let blob_hash = copywraith_core::content::hash_bytes(bytes);
        let image = source
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(bytes),
                &blob_hash,
                Some("Preview"),
            )
            .unwrap()
            .unwrap();
        source
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET synced = 1 WHERE id = ?1",
                params![secret.id],
            )
            .unwrap();

        let (_export_dir, path, summary) = export_file(&source, true);
        assert_eq!(summary.entries, 3);
        assert_eq!(summary.blobs, 1);
        assert_eq!(summary.left_out_missing, 0);
        assert_eq!(summary.bytes, std::fs::metadata(&path).unwrap().len());
        let content = std::fs::read_to_string(&path).unwrap();
        let mut lines = content.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(header["format"], HISTORY_EXPORT_FORMAT);
        assert_eq!(header["version"], HISTORY_EXPORT_VERSION);
        assert!(header.get("server_id").is_none());
        let last_line = content.lines().last().unwrap();
        let footer: serde_json::Value = serde_json::from_str(last_line).unwrap();
        assert_eq!(footer["type"], "end");
        assert_eq!(footer["entries"], 3);
        assert_eq!(footer["blobs"], 1);
        assert_eq!(footer["left_out_missing"], 0);

        let (_target_dir, target) = temp_storage();
        let imported = target.import_history_file(&path).unwrap();
        assert_eq!(imported.imported, 3);
        assert_eq!(imported.skipped, 0);
        assert_eq!(imported.blobs, 1);

        let restored_plain = target.get_entry(&plain.id).unwrap().unwrap();
        assert!(restored_plain.starred);
        assert_eq!(
            restored_plain.flavors.text_plain.as_deref(),
            Some("plain note")
        );
        let restored_secret = target.get_entry(&secret.id).unwrap().unwrap();
        assert!(restored_secret.sensitive);
        let restored_image = target.get_entry(&image.id).unwrap().unwrap();
        assert_eq!(restored_image.source_app.as_deref(), Some("Preview"));
        assert_eq!(
            target.get_blob(&blob_hash).unwrap().as_deref(),
            Some(&bytes[..])
        );
        assert_eq!(target.get_entries(10, 0, false, None).unwrap().len(), 3);
        assert!(target.get_unsynced_entries().unwrap().is_empty());

        let repeated = target.import_history_file(&path).unwrap();
        assert_eq!(repeated.imported, 0);
        assert_eq!(repeated.skipped, 3);
        assert_eq!(target.get_entries(10, 0, false, None).unwrap().len(), 3);
    }

    #[test]
    fn an_imported_clip_does_not_undo_a_star_the_server_has() {
        // The backup is older than the star that another device gave the clip.
        let (_source_dir, source) = temp_storage();
        let clip = insert_text_entry(&source, "starred after the backup");
        let (_export_dir, path, _) = export_file(&source, false);

        let (_target_dir, target) = temp_storage();
        assert_eq!(target.import_history_file(&path).unwrap().imported, 1);
        assert!(
            target.get_unsynced_entries().unwrap().is_empty(),
            "a push would send the clip without its star and with the current time"
        );

        // The next pull tells this device about the star.
        let hash = text_flavors("starred after the backup").payload_hash(ContentType::Text, None);
        assert!(target
            .apply_remote_star_state_by_content_hash(&hash, true)
            .unwrap());
        assert!(target.get_entry(&clip.id).unwrap().unwrap().starred);

        // A star the user changes here still goes to the server.
        assert!(!target.toggle_star(&clip.id).unwrap());
        assert_eq!(target.get_unsynced_entries().unwrap().len(), 1);
    }

    #[test]
    fn export_leaves_out_sensitive_clips_until_asked() {
        let (_source_dir, source) = temp_storage();
        insert_text_entry(&source, "ordinary clip");
        let secret = insert_text_entry(&source, "password: invented-secret");

        let (_without_dir, without_path, without) = export_file(&source, false);
        assert_eq!(without.entries, 1);
        let without_text = std::fs::read_to_string(&without_path).unwrap();
        assert!(!without_text.contains("password: invented-secret"));
        let (_target_dir, target) = temp_storage();
        let result = target.import_history_file(&without_path).unwrap();
        assert_eq!(result.imported, 1);
        assert!(target.get_entry(&secret.id).unwrap().is_none());
        assert_eq!(target.get_entries(10, 0, false, None).unwrap().len(), 1);

        let (_with_dir, with_path, with) = export_file(&source, true);
        assert_eq!(with.entries, 2);
        assert!(std::fs::read_to_string(&with_path)
            .unwrap()
            .contains("password: invented-secret"));
        let (_target_dir2, target2) = temp_storage();
        let result = target2.import_history_file(&with_path).unwrap();
        assert_eq!(result.imported, 2);
        assert!(target2.get_entry(&secret.id).unwrap().unwrap().sensitive);
    }

    #[test]
    fn export_treats_detected_sensitive_text_as_sensitive_even_when_row_flag_is_clear() {
        let (_source_dir, source) = temp_storage();
        let entry = insert_text_entry(&source, "password: invented-secret");
        source
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET sensitive = 0 WHERE id = ?1",
                params![entry.id],
            )
            .unwrap();

        let (_without_dir, without_path, without) = export_file(&source, false);
        assert_eq!(without.entries, 0);
        let without_text = std::fs::read_to_string(&without_path).unwrap();
        assert!(!without_text.contains("password: invented-secret"));

        let (_with_dir, with_path, with) = export_file(&source, true);
        assert_eq!(with.entries, 1);
        let with_text = std::fs::read_to_string(&with_path).unwrap();
        let entry_line = with_text
            .lines()
            .find(|line| line.contains(r#""type":"entry""#))
            .expect("entry line");
        let parsed: serde_json::Value = serde_json::from_str(entry_line).unwrap();
        assert_eq!(parsed["sensitive"], true);
    }

    #[test]
    fn export_leaves_out_clips_with_missing_or_damaged_pictures_and_counts_them() {
        let (dir, source) = temp_storage();
        insert_text_entry(&source, "kept text clip");
        let healthy_bytes = b"healthy picture payload";
        let healthy_hash = copywraith_core::content::hash_bytes(healthy_bytes);
        source
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(healthy_bytes),
                &healthy_hash,
                None,
            )
            .unwrap()
            .unwrap();
        let missing_bytes = b"missing picture payload";
        let missing_hash = copywraith_core::content::hash_bytes(missing_bytes);
        let missing_entry = source
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(missing_bytes),
                &missing_hash,
                None,
            )
            .unwrap()
            .unwrap();
        let damaged_bytes = b"damaged picture payload";
        let damaged_hash = copywraith_core::content::hash_bytes(damaged_bytes);
        let damaged_entry = source
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(damaged_bytes),
                &damaged_hash,
                None,
            )
            .unwrap()
            .unwrap();
        let blob_dir = dir.path().join("blobs");
        std::fs::remove_file(blob_dir.join(&missing_hash)).unwrap();
        std::fs::write(blob_dir.join(&damaged_hash), b"truncated").unwrap();

        let (_export_dir, path, summary) = export_file(&source, true);
        assert_eq!(summary.entries, 2);
        assert_eq!(summary.blobs, 1);
        assert_eq!(summary.left_out_missing, 2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&missing_entry.id));
        assert!(!text.contains(&damaged_entry.id));
        assert!(text.contains("kept text clip"));
        let footer: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(footer["left_out_missing"], 2);

        let (_target_dir, target) = temp_storage();
        let result = target.import_history_file(&path).unwrap();
        assert_eq!(result.imported, 2);
        assert!(target.get_entry(&missing_entry.id).unwrap().is_none());
        assert!(target.get_entry(&damaged_entry.id).unwrap().is_none());
    }

    #[test]
    fn import_rejects_damaged_or_unsupported_files_without_writing() {
        let (_source_dir, source) = temp_storage();
        insert_text_entry(&source, "exported text");
        let (_export_dir, path, _) = export_file(&source, true);
        let original = std::fs::read_to_string(&path).unwrap();
        let (_target_dir, target) = temp_storage();

        let wrong_version = original.replacen(r#""version":1"#, r#""version":99"#, 1);
        std::fs::write(&path, &wrong_version).unwrap();
        let error = target.import_history_file(&path).unwrap_err();
        assert!(error
            .to_string()
            .contains("Unsupported history export version"));

        let wrong_format = original.replacen("copywraith-local-history", "something-else", 1);
        std::fs::write(&path, &wrong_format).unwrap();
        let error = target.import_history_file(&path).unwrap_err();
        assert!(error
            .to_string()
            .contains("Not a Copywraith history export"));

        let tampered = original.replacen("exported text", "tampered text", 1);
        std::fs::write(&path, &tampered).unwrap();
        let error = target.import_history_file(&path).unwrap_err();
        assert!(error.to_string().contains("checksum"));

        let absent_hash = "a".repeat(64);
        let missing_blob_entry = serde_json::json!({
            "type": "entry",
            "id": Ulid::generate().to_string(),
            "content_type": "image",
            "blob_hash": absent_hash,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        });
        valid_fixture(&path, &[missing_blob_entry.to_string()], 1, 0);
        let error = target.import_history_file(&path).unwrap_err();
        assert!(error.to_string().contains("missing picture or file"));

        let bad_id_entry = serde_json::json!({
            "type": "entry",
            "id": "not-a-ulid",
            "content_type": "text",
            "text_plain": "bad id",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        });
        valid_fixture(&path, &[bad_id_entry.to_string()], 1, 0);
        let error = target.import_history_file(&path).unwrap_err();
        assert!(error.to_string().contains("invalid clip id"));

        assert!(target.get_entries(10, 0, false, None).unwrap().is_empty());
        assert!(
            target
                .db
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM entries", [], |row| row
                    .get::<_, i64>(0))
                .unwrap()
                == 0
        );
    }

    #[test]
    fn import_ignores_unknown_entry_fields_and_defaults_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.jsonl");
        let id = Ulid::generate().to_string();
        let entry = serde_json::json!({
            "type": "entry",
            "id": id,
            "content_type": "text",
            "text_plain": "from a future version",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "future_field": { "anything": true }
        });
        valid_fixture(&path, &[entry.to_string()], 1, 0);

        let (_target_dir, target) = temp_storage();
        let result = target.import_history_file(&path).unwrap();
        assert_eq!(result.imported, 1);
        let stored = target.get_entry(&id).unwrap().unwrap();
        assert_eq!(
            stored.flavors.text_plain.as_deref(),
            Some("from a future version")
        );
        assert!(!stored.starred);
        assert!(!stored.sensitive);
    }

    #[test]
    fn import_brings_back_a_clip_that_rests_in_the_graveyard() {
        let (_dir, storage) = temp_storage();
        ensure_entries_column(&storage.db.lock().unwrap(), "deleted_at", "TEXT").unwrap();
        let deleted = insert_text_entry(&storage, "deleted by accident");
        insert_text_entry(&storage, "still in the history");
        let (_export_dir, path, _) = export_file(&storage, true);
        storage
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET deleted_at = '2026-06-01T12:00:00+00:00' WHERE id = ?1",
                params![deleted.id],
            )
            .unwrap();

        let result = storage.import_history_file(&path).unwrap();
        assert_eq!((result.imported, result.skipped), (1, 1));
        let resting: i64 = storage
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE deleted_at IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(resting, 0);
    }

    #[test]
    fn export_keeps_local_only_and_skips_graveyard_rows_when_columns_exist() {
        let (_source_dir, source) = temp_storage();
        {
            let db = source.db.lock().unwrap();
            ensure_entries_column(&db, "local_only", "INTEGER DEFAULT 0").unwrap();
            ensure_entries_column(&db, "deleted_at", "TEXT").unwrap();
        }
        let active = insert_text_entry(&source, "active clip");
        let local = insert_text_entry(&source, "local only clip");
        let deleted = insert_text_entry(&source, "deleted clip");
        {
            let db = source.db.lock().unwrap();
            db.execute(
                "UPDATE entries SET local_only = 1 WHERE id = ?1",
                params![local.id],
            )
            .unwrap();
            db.execute(
                "UPDATE entries SET deleted_at = '2026-01-01T00:00:00+00:00' WHERE id = ?1",
                params![deleted.id],
            )
            .unwrap();
        }

        let (_export_dir, path, summary) = export_file(&source, true);
        assert_eq!(summary.entries, 2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&deleted.id));
        assert!(text.contains(&active.id));
        assert!(text.contains(&local.id));
        assert!(text.contains(r#""local_only":true"#));

        let (_target_dir, target) = temp_storage();
        {
            let db = target.db.lock().unwrap();
            ensure_entries_column(&db, "local_only", "INTEGER DEFAULT 0").unwrap();
        }
        let imported = target.import_history_file(&path).unwrap();
        assert_eq!(imported.imported, 2);
        let local_only: i32 = target
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT local_only FROM entries WHERE id = ?1",
                params![local.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(local_only, 1);
        assert!(target.get_entry(&deleted.id).unwrap().is_none());
    }
}
