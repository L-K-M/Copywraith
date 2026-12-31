use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use chrono::Utc;
use copywraith_core::content::{base64_to_bytes, hash_bytes};
use copywraith_core::models::{ClipboardEntry, ClipboardFlavors, ContentType};
use rusqlite::{params, Connection, OptionalExtension};
use ulid::Ulid;

use crate::crypto;

#[path = "storage/sync.rs"]
mod sync;

pub struct Storage {
    db: Mutex<Connection>,
    blob_dir: PathBuf,
    /// Unfiltered row count, kept in step with inserts and deletes so list and
    /// health requests do not run COUNT(*) over the whole history.
    entry_count: AtomicU64,
    migration_lock: Mutex<()>,
    rows_encrypted: AtomicBool,
    blobs_encrypted: AtomicBool,
    migration_attempted: AtomicBool,
    blob_lock: Mutex<()>,
}

/// One entry in a list response plus whether its text was withheld because the
/// stored ciphertext could not be read.
pub struct ListedEntry {
    pub entry: ClipboardEntry,
    pub unreadable: bool,
}

const ENTRY_SELECT_COLUMNS: &str =
    "id, content_type, text_content, text_plain, text_html, text_rtf, blob_hash, blob_size, source_app, starred, sensitive, created_at, updated_at";

type StoredTextFields = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

type FlavorBackfillRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Records that `backfill_flavor_columns` has run, so it is not repeated.
const FLAVOR_BACKFILL_VERSION_KEY: &str = "flavor_backfill_version";
const FLAVOR_BACKFILL_VERSION: i64 = 1;

/// Done markers for the encrypted-storage versions. They are written only
/// after that part of the work is complete, so a crash at any point simply
/// leaves the marker missing and the next start repeats the idempotent step.
/// Existing servers with a password but without these markers get their
/// plaintext remnants cleaned up once after upgrading.
const ENCRYPTED_ROWS_VERSION_KEY: &str = "encrypted_rows_version";
const ENCRYPTED_BLOBS_VERSION_KEY: &str = "encrypted_blobs_version";

/// Rows read per batch while migrating the entries table. Keeps memory bounded
/// on large histories.
const MIGRATION_BATCH_ROWS: i64 = 500;

/// Prefix of temporary files written before an atomic blob rename. They are
/// hidden from the blob directory scan and cleaned up on startup.
const BLOB_TEMP_PREFIX: &str = ".tmp-";

const ENTRIES_FTS_SCHEMA_VERSION_KEY: &str = "entries_fts_schema_version";
const ENTRIES_FTS_SCHEMA_VERSION: i64 = 2;
const ENCRYPTED_TEXT_PREFIX_LIKE: &str = "ENC:1:%";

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

    let mut last_id = String::new();
    loop {
        let rows: Vec<FlavorBackfillRow> = {
            let mut stmt = conn.prepare(
                "SELECT id, content_type, text_content, text_plain, text_html, text_rtf, search_text
                 FROM entries
                 WHERE id > ?1
                 ORDER BY id
                 LIMIT 500",
            )?;
            let rows = stmt
                .query_map(params![last_id], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        if rows.is_empty() {
            break;
        }

        for (id, content_type_raw, text_content, text_plain, text_html, text_rtf, search_text) in
            rows
        {
            last_id = id.clone();
            let content_type = content_type_raw
                .parse::<ContentType>()
                .unwrap_or(ContentType::Text);

            let prev_text_plain = text_plain.clone();
            let prev_text_html = text_html.clone();
            let prev_text_rtf = text_rtf.clone();

            let flavors = ClipboardFlavors {
                text_plain,
                text_html,
                text_rtf,
                file_list: None,
            }
            .merge_legacy(content_type, text_content.as_deref());

            let next_text_content = flavors.to_legacy_text_content(content_type);
            let next_search_text = flavors.best_plain_text();
            let next_text_plain = flavors.text_plain.clone();
            let next_text_html = flavors.text_html.clone();
            let next_text_rtf = flavors.text_rtf.clone();

            if text_content != next_text_content
                || search_text != next_search_text
                || prev_text_plain != next_text_plain
                || prev_text_html != next_text_html
                || prev_text_rtf != next_text_rtf
            {
                conn.execute(
                    "UPDATE entries
                     SET text_content = ?1,
                         text_plain = ?2,
                         text_html = ?3,
                         text_rtf = ?4,
                         search_text = ?5
                     WHERE id = ?6",
                    params![
                        next_text_content,
                        next_text_plain,
                        next_text_html,
                        next_text_rtf,
                        next_search_text,
                        id
                    ],
                )?;
            }
        }
    }

    Ok(())
}

/// Fill flavor columns for rows written before they existed, once.
///
/// The backfill reads every row into memory and strips HTML/RTF for each. It
/// used to run on every start, and with encryption active it also rewrote
/// every row created since the previous start: independently encrypted
/// copies of the same text never compare equal. Every row written since the
/// flavor columns were added already has them, so one pass per database is
/// enough.
fn ensure_flavor_columns_backfilled(conn: &Connection) -> anyhow::Result<()> {
    let stored_version = conn
        .query_row(
            "SELECT value FROM metadata WHERE key = ?1",
            params![FLAVOR_BACKFILL_VERSION_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|value| value.parse::<i64>().ok());
    // A newer marker (after a downgrade) also means the work is done.
    if stored_version.is_some_and(|version| version >= FLAVOR_BACKFILL_VERSION) {
        return Ok(());
    }

    // One transaction: the marker is recorded only with completed work, and
    // the per-row updates do not each pay a synchronous commit.
    let tx = conn.unchecked_transaction()?;
    backfill_flavor_columns(&tx)?;
    tx.execute(
        "INSERT INTO metadata (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![
            FLAVOR_BACKFILL_VERSION_KEY,
            FLAVOR_BACKFILL_VERSION.to_string()
        ],
    )?;
    tx.commit()?;
    Ok(())
}

fn rebuild_entries_fts(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(&format!(
        "
        DROP TRIGGER IF EXISTS entries_ai;
        DROP TRIGGER IF EXISTS entries_ad;
        DROP TRIGGER IF EXISTS entries_au;
        DROP TABLE IF EXISTS entries_fts;

        CREATE VIRTUAL TABLE entries_fts USING fts5(
            search_text,
            content='entries',
            content_rowid='rowid'
        );

        CREATE TRIGGER entries_ai AFTER INSERT ON entries
        WHEN new.search_text IS NOT NULL AND new.search_text NOT LIKE '{encrypted_prefix}' BEGIN
            INSERT INTO entries_fts(rowid, search_text) VALUES (new.rowid, new.search_text);
        END;
        CREATE TRIGGER entries_ad AFTER DELETE ON entries BEGIN
            INSERT INTO entries_fts(entries_fts, rowid, search_text)
            SELECT 'delete', old.rowid, old.search_text
            WHERE old.search_text IS NOT NULL AND old.search_text NOT LIKE '{encrypted_prefix}';
        END;
        CREATE TRIGGER entries_au AFTER UPDATE ON entries BEGIN
            INSERT INTO entries_fts(entries_fts, rowid, search_text)
            SELECT 'delete', old.rowid, old.search_text
            WHERE old.search_text IS NOT NULL AND old.search_text NOT LIKE '{encrypted_prefix}';
            INSERT INTO entries_fts(rowid, search_text)
            SELECT new.rowid, new.search_text
            WHERE new.search_text IS NOT NULL AND new.search_text NOT LIKE '{encrypted_prefix}';
        END;
        ",
        encrypted_prefix = ENCRYPTED_TEXT_PREFIX_LIKE,
    ))?;

    conn.execute(
        "INSERT INTO entries_fts(rowid, search_text)
         SELECT rowid, search_text
         FROM entries
         WHERE search_text IS NOT NULL
           AND search_text NOT LIKE ?1",
        params![ENCRYPTED_TEXT_PREFIX_LIKE],
    )?;

    conn.execute(
        "INSERT INTO entries_fts(entries_fts) VALUES('optimize')",
        [],
    )?;

    Ok(())
}

fn sqlite_object_exists(
    conn: &Connection,
    object_type: &str,
    object_name: &str,
) -> anyhow::Result<bool> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = ?1 AND name = ?2 LIMIT 1",
            params![object_type, object_name],
            |row| row.get(0),
        )
        .optional()?;

    Ok(exists.is_some())
}

fn ensure_entries_fts_schema(conn: &Connection) -> anyhow::Result<()> {
    let stored_version = conn
        .query_row(
            "SELECT value FROM metadata WHERE key = ?1",
            params![ENTRIES_FTS_SCHEMA_VERSION_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|value| value.parse::<i64>().ok());

    let fts_objects_present = sqlite_object_exists(conn, "table", "entries_fts")?
        && sqlite_object_exists(conn, "trigger", "entries_ai")?
        && sqlite_object_exists(conn, "trigger", "entries_ad")?
        && sqlite_object_exists(conn, "trigger", "entries_au")?;

    if stored_version == Some(ENTRIES_FTS_SCHEMA_VERSION) && fts_objects_present {
        return Ok(());
    }

    rebuild_entries_fts(conn)?;
    conn.execute(
        "INSERT INTO metadata (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![
            ENTRIES_FTS_SCHEMA_VERSION_KEY,
            ENTRIES_FTS_SCHEMA_VERSION.to_string()
        ],
    )?;

    Ok(())
}

/// Encrypt text that came from a client. It is always plaintext, whatever it
/// looks like.
fn encrypt_optional_text(dek: &[u8; 32], value: Option<String>) -> anyhow::Result<Option<String>> {
    value
        .map(|text| crypto::encrypt_text(dek, &text))
        .transpose()
}

fn decrypt_optional_text(dek: &[u8; 32], value: Option<String>) -> anyhow::Result<Option<String>> {
    match value {
        Some(text) if !crypto::is_encrypted_text(&text) => Ok(Some(text)),
        Some(text) => Ok(Some(crypto::decrypt_text(dek, &text)?)),
        None => Ok(None),
    }
}

fn decrypt_entry_text_fields(entry: &mut ClipboardEntry, dek: &[u8; 32]) -> anyhow::Result<()> {
    entry.text_content = decrypt_optional_text(dek, entry.text_content.take())?;
    entry.flavors.text_plain = decrypt_optional_text(dek, entry.flavors.text_plain.take())?;
    entry.flavors.text_html = decrypt_optional_text(dek, entry.flavors.text_html.take())?;
    entry.flavors.text_rtf = decrypt_optional_text(dek, entry.flavors.text_rtf.take())?;

    // row_to_entry parses file_list from the stored (possibly encrypted)
    // text_content before decryption. Discard that derived list so
    // merge_legacy rebuilds it from the decrypted file names.
    entry.flavors.file_list = None;
    entry.flavors = entry
        .flavors
        .clone()
        .merge_legacy(entry.content_type, entry.text_content.as_deref());
    entry.text_content = entry
        .text_content
        .clone()
        .or_else(|| entry.flavors.to_legacy_text_content(entry.content_type));
    entry.sensitive |= entry.flavors.contains_sensitive_data();

    Ok(())
}

/// A row whose ciphertext cannot be read still keeps its metadata in lists so
/// one damaged row does not fail the whole page. Its text is hidden and it is
/// marked sensitive so clients never display or sync ciphertext as content.
fn redact_unreadable_entry(entry: &mut ClipboardEntry) {
    entry.text_content = None;
    entry.flavors = ClipboardFlavors::default();
    entry.sensitive = true;
}

/// True when `stored` has the full encrypted-text envelope shape: prefix,
/// valid base64, and at least a nonce plus authentication tag. A value in that
/// shape is treated as ciphertext even if it was wrapped with an earlier key;
/// treating it as plaintext would encrypt it a second time and lose it.
fn has_encrypted_text_envelope(stored: &str) -> bool {
    let Some(payload) = stored.strip_prefix("ENC:1:") else {
        return false;
    };
    copywraith_core::content::base64_to_bytes(payload)
        .is_ok_and(|combined| combined.len() >= 12 + 16)
}

/// Encrypt one stored text field during migration unless it already has the
/// ciphertext envelope. Returns the value and whether it changed.
fn migrate_text_field(
    dek: &[u8; 32],
    value: Option<String>,
) -> anyhow::Result<(Option<String>, bool)> {
    match value {
        Some(text) => {
            if has_encrypted_text_envelope(&text) {
                Ok((Some(text), false))
            } else {
                Ok((Some(crypto::encrypt_text(dek, &text)?), true))
            }
        }
        None => Ok((None, false)),
    }
}

fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Write `data` to `dir/file_name` through a unique temporary file, fsync and
/// rename so a crash or full disk never leaves a partial file at the final
/// path.
fn write_file_atomic(dir: &Path, file_name: &str, data: &[u8]) -> anyhow::Result<()> {
    let final_path = dir.join(file_name);
    let temp_name = format!("{}{}-{}", BLOB_TEMP_PREFIX, file_name, Ulid::generate());
    let temp_path = dir.join(&temp_name);

    let result = (|| -> anyhow::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp_path, &final_path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result?;
    sync_parent_dir(&final_path);
    Ok(())
}

fn cleanup_stale_blob_temp_files(blob_dir: &Path) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(blob_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(BLOB_TEMP_PREFIX) && entry.path().is_file() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

/// Case-insensitive substring check. ASCII needles avoid allocating a
/// lowercased copy of every scanned entry; Unicode needles fall back to the
/// full Unicode lowercase mapping.
fn contains_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        let haystack = haystack.as_bytes();
        let needle = needle_lower.as_bytes();
        if haystack.len() < needle.len() {
            return false;
        }
        return haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle));
    }
    haystack.to_lowercase().contains(needle_lower)
}

impl Storage {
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

        let mut conn = Connection::open(&db_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600))?;
        }
        conn.execute_batch(
            "
            PRAGMA journal_mode=WAL;
            PRAGMA foreign_keys=ON;
            -- Synced rows are not retried after acknowledgment; retain durability.
            PRAGMA synchronous=FULL;
            -- Wait rather than fail when concurrent requests contend.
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
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS metadata (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_entries_created_at ON entries(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_entries_starred ON entries(starred) WHERE starred = 1;
            CREATE INDEX IF NOT EXISTS idx_entries_content_type ON entries(content_type);
            CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_content_hash ON entries(content_hash);
            CREATE INDEX IF NOT EXISTS idx_entries_updated_at_id ON entries(updated_at DESC, id DESC);
            DROP INDEX IF EXISTS idx_entries_updated_at;

            CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
                search_text,
                content='entries',
                content_rowid='rowid'
            );

            CREATE TRIGGER IF NOT EXISTS entries_ai AFTER INSERT ON entries
            WHEN new.search_text IS NOT NULL AND new.search_text NOT LIKE 'ENC:1:%' BEGIN
                INSERT INTO entries_fts(rowid, search_text) VALUES (new.rowid, new.search_text);
            END;
            CREATE TRIGGER IF NOT EXISTS entries_ad AFTER DELETE ON entries BEGIN
                INSERT INTO entries_fts(entries_fts, rowid, search_text)
                SELECT 'delete', old.rowid, old.search_text
                WHERE old.search_text IS NOT NULL AND old.search_text NOT LIKE 'ENC:1:%';
            END;
            CREATE TRIGGER IF NOT EXISTS entries_au AFTER UPDATE ON entries BEGIN
                INSERT INTO entries_fts(entries_fts, rowid, search_text)
                SELECT 'delete', old.rowid, old.search_text
                WHERE old.search_text IS NOT NULL AND old.search_text NOT LIKE 'ENC:1:%';
                INSERT INTO entries_fts(rowid, search_text)
                SELECT new.rowid, new.search_text
                WHERE new.search_text IS NOT NULL AND new.search_text NOT LIKE 'ENC:1:%';
            END;
            ",
        )?;

        // Migration: add sensitive column if missing (existing databases)
        ensure_entries_column(&conn, "sensitive", "INTEGER DEFAULT 0")?;

        ensure_entries_column(&conn, "text_plain", "TEXT")?;
        ensure_entries_column(&conn, "text_html", "TEXT")?;
        ensure_entries_column(&conn, "text_rtf", "TEXT")?;
        ensure_entries_column(&conn, "search_text", "TEXT")?;

        ensure_flavor_columns_backfilled(&conn)?;
        ensure_entries_fts_schema(&conn)?;
        sync::initialize(&mut conn)?;
        // Re-key adopted rich rows along with their retained generation.
        conn.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS entries_sync_rekey AFTER UPDATE OF content_hash ON entries
             WHEN new.content_hash <> old.content_hash BEGIN
               UPDATE sync_generations SET content_hash = new.content_hash WHERE id = new.id;
               UPDATE sync_heads SET content_hash = new.content_hash WHERE generation_id = new.id;
             END;"
        )?;
        cleanup_stale_blob_temp_files(&blob_dir)?;
        let version_marker = |key: &str| -> anyhow::Result<bool> {
            let value: Option<String> = conn
                .query_row(
                    "SELECT value FROM metadata WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(value.is_some())
        };
        let rows_encrypted = version_marker(ENCRYPTED_ROWS_VERSION_KEY)?;
        let blobs_encrypted = version_marker(ENCRYPTED_BLOBS_VERSION_KEY)?;
        let entry_count: u64 = conn.query_row("SELECT COUNT(*) FROM entries", [], |row| {
            row.get::<_, i64>(0).map(|count| count as u64)
        })?;

        Ok(Self {
            db: Mutex::new(conn),
            blob_dir,
            entry_count: AtomicU64::new(entry_count),
            migration_lock: Mutex::new(()),
            rows_encrypted: AtomicBool::new(rows_encrypted),
            blobs_encrypted: AtomicBool::new(blobs_encrypted),
            migration_attempted: AtomicBool::new(false),
            blob_lock: Mutex::new(()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_entry(
        &self,
        content_type: ContentType,
        flavors: &ClipboardFlavors,
        blob_base64: Option<&str>,
        source_app: Option<&str>,
        starred: Option<bool>,
        content_hash: &str,
        dek: Option<&[u8; 32]>,
    ) -> anyhow::Result<(ClipboardEntry, bool)> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if sync::legacy_create_is_retired(&tx, content_hash)? {
            return Err(copywraith_core::sync_protocol::SyncProtocolError::LegacyRecreation.into());
        }
        let result = self.create_entry_in(
            &tx,
            content_type,
            flavors,
            blob_base64,
            source_app,
            starred,
            content_hash,
            dek,
        )?;
        tx.commit()?;
        if result.1 {
            self.entry_count.fetch_add(1, Ordering::Relaxed);
        }
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_entry_in(
        &self,
        db: &Connection,
        content_type: ContentType,
        flavors: &ClipboardFlavors,
        blob_base64: Option<&str>,
        source_app: Option<&str>,
        starred: Option<bool>,
        content_hash: &str,
        dek: Option<&[u8; 32]>,
    ) -> anyhow::Result<(ClipboardEntry, bool)> {
        // A rich row stored by v1 may occupy the incoming plain text's
        // digest. Move it under the DB lock, after verifying the decrypted
        // flavors. A new rich upload must find that same row by its old key.
        let legacy = if blob_base64.is_none() {
            flavors.legacy_rich_hash(content_type, None)
        } else {
            None
        };
        let lookup = legacy.as_deref().unwrap_or(content_hash);
        let previous = db
            .query_row(
                &format!(
                    "SELECT {ENTRY_SELECT_COLUMNS} FROM entries WHERE content_hash = ?1
                      AND blob_hash IS NULL AND content_type IN ('html','rtf','file')"
                ),
                [lookup],
                row_to_entry,
            )
            .optional()?;
        if let Some(mut old) = previous {
            if let Some(key) = dek {
                decrypt_entry_text_fields(&mut old, key)?;
            }
            if old
                .flavors
                .legacy_rich_hash(old.content_type, None)
                .as_deref()
                == Some(lookup)
            {
                let hash = old.flavors.payload_hash(old.content_type, None);
                db.execute(
                    "UPDATE entries SET content_hash = ?1 WHERE id = ?2",
                    params![hash, old.id],
                )?;
            }
        }

        // Check for existing entry with same content hash
        let existing: Option<ClipboardEntry> = db
            .query_row(
                &format!(
                    "SELECT {} FROM entries WHERE content_hash = ?1",
                    ENTRY_SELECT_COLUMNS
                ),
                params![content_hash],
                row_to_entry,
            )
            .optional()?;

        if let Some(mut entry) = existing {
            // A failed duplicate must leave both the star and the cursor untouched.
            if let Some(dek) = dek {
                decrypt_entry_text_fields(&mut entry, dek)?;
            }
            if let (Some(encoded), Some(hash)) = (blob_base64, &entry.blob_hash) {
                let bytes = base64_to_bytes(encoded)?;
                anyhow::ensure!(
                    hash_bytes(&bytes) == *hash,
                    "Duplicate blob does not match the stored entry"
                );
                self.store_blob(&bytes, hash, dek)?;
            }
            // Update timestamp to bring to top
            let now = Utc::now();
            let next_starred = starred.unwrap_or(entry.starred);
            entry.starred = next_starred;
            entry.updated_at = now;
            db.execute(
                "UPDATE entries SET updated_at = ?1, starred = ?2 WHERE id = ?3",
                params![now.to_rfc3339(), next_starred as i32, entry.id],
            )?;
            return Ok((entry, false));
        }

        let resolved_flavors = flavors.clone().merge_legacy(content_type, None);
        let legacy_text_content = resolved_flavors.to_legacy_text_content(content_type);
        let search_text = resolved_flavors.best_plain_text();

        // Process blob data
        let (blob_hash, blob_size) = if let Some(b64) = blob_base64 {
            let bytes = base64_to_bytes(b64)?;
            let hash = hash_bytes(&bytes);
            let size = bytes.len() as u64;

            if !copywraith_core::content::is_valid_hash(&hash) {
                anyhow::bail!("Generated invalid blob hash");
            }
            self.store_blob(&bytes, &hash, dek)?;

            (Some(hash), Some(size))
        } else {
            (None, None)
        };

        let now = Utc::now();
        let id = Ulid::generate().to_string();
        let starred = starred.unwrap_or(false);

        let sensitive = resolved_flavors.contains_sensitive_data();

        // Encrypt text fields if DEK is available
        let (
            stored_text_content,
            stored_text_plain,
            stored_text_html,
            stored_text_rtf,
            stored_search_text,
        ) = if let Some(dek) = dek {
            (
                encrypt_optional_text(dek, legacy_text_content.clone())?,
                encrypt_optional_text(dek, resolved_flavors.text_plain.clone())?,
                encrypt_optional_text(dek, resolved_flavors.text_html.clone())?,
                encrypt_optional_text(dek, resolved_flavors.text_rtf.clone())?,
                encrypt_optional_text(dek, search_text.clone())?,
            )
        } else {
            (
                legacy_text_content.clone(),
                resolved_flavors.text_plain.clone(),
                resolved_flavors.text_html.clone(),
                resolved_flavors.text_rtf.clone(),
                search_text.clone(),
            )
        };

        db.execute(
            "INSERT INTO entries (id, content_type, text_content, text_plain, text_html, text_rtf, search_text, blob_hash, blob_size, content_hash, source_app, starred, sensitive, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                id,
                content_type.as_str(),
                stored_text_content,
                stored_text_plain,
                stored_text_html,
                stored_text_rtf,
                stored_search_text,
                blob_hash,
                blob_size.map(|s| s as i64),
                content_hash,
                source_app,
                starred as i32,
                sensitive as i32,
                now.to_rfc3339(),
                now.to_rfc3339(),
            ],
        )?;
        let entry = ClipboardEntry {
            id,
            content_type,
            text_content: legacy_text_content,
            blob_hash,
            blob_size,
            source_app: source_app.map(|s| s.to_string()),
            flavors: resolved_flavors,
            starred,
            sensitive,
            created_at: now,
            updated_at: now,
        };

        Ok((entry, true))
    }

    pub fn has_blob_entry(&self, content_hash: &str, kind: ContentType) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let exists: i64 = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE content_hash = ?1 AND content_type = ?2 AND blob_hash IS NOT NULL)",
            params![content_hash, kind.as_str()],
            |row| row.get(0),
        )?;
        Ok(exists != 0)
    }

    pub fn get_entry(
        &self,
        id: &str,
        dek: Option<&[u8; 32]>,
    ) -> anyhow::Result<Option<ClipboardEntry>> {
        let db = self.db.lock().unwrap();
        let entry = db
            .query_row(
                &format!("SELECT {} FROM entries WHERE id = ?1", ENTRY_SELECT_COLUMNS),
                params![id],
                row_to_entry,
            )
            .optional()?;

        match (entry, dek) {
            (Some(mut e), Some(dek)) => {
                decrypt_entry_text_fields(&mut e, dek)?;
                Ok(Some(e))
            }
            (e, _) => Ok(e),
        }
    }

    /// Fetch one entry for an API response, reporting an unreadable row like
    /// the list endpoint instead of returning an error.
    pub fn get_entry_checked(
        &self,
        id: &str,
        dek: Option<&[u8; 32]>,
    ) -> anyhow::Result<Option<ListedEntry>> {
        let Some(mut entry) = self.get_entry(id, None)? else {
            return Ok(None);
        };
        let mut unreadable = false;
        if let Some(dek) = dek {
            if let Err(error) = decrypt_entry_text_fields(&mut entry, dek) {
                tracing::warn!(
                    "Entry {} could not be decrypted; hiding its text: {}",
                    entry.id,
                    error
                );
                redact_unreadable_entry(&mut entry);
                unreadable = true;
            }
        }
        Ok(Some(ListedEntry { entry, unreadable }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_entries(
        &self,
        limit: u32,
        offset: u32,
        before_updated_at: Option<&str>,
        before_id: Option<&str>,
        content_type: Option<ContentType>,
        starred_only: bool,
        search: Option<&str>,
        dek: Option<&[u8; 32]>,
    ) -> anyhow::Result<(Vec<ClipboardEntry>, u64)> {
        let (entries, total) = self.list_entries_checked(
            limit,
            offset,
            before_updated_at,
            before_id,
            content_type,
            starred_only,
            search,
            dek,
        )?;
        Ok((
            entries.into_iter().map(|listed| listed.entry).collect(),
            total,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_entries_checked(
        &self,
        limit: u32,
        offset: u32,
        before_updated_at: Option<&str>,
        before_id: Option<&str>,
        content_type: Option<ContentType>,
        starred_only: bool,
        search: Option<&str>,
        dek: Option<&[u8; 32]>,
    ) -> anyhow::Result<(Vec<ListedEntry>, u64)> {
        let db = self.db.lock().unwrap();
        let effective_offset = if before_updated_at.is_some() {
            0
        } else {
            offset
        };

        // When encryption is active and a search term is provided, we can't use
        // FTS on ciphertext. Fall back to in-memory substring search.
        let encryption_active = dek.is_some();
        let use_fts = search.is_some() && !encryption_active;
        let memory_search = search.is_some() && encryption_active;
        let search_term = search.map(|s| s.to_lowercase());

        let mut conditions = Vec::new();
        let mut params_vec: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(ct) = content_type {
            conditions.push(format!("e.content_type = ?{}", params_vec.len() + 1));
            params_vec.push(Box::new(ct.as_str().to_string()));
        }

        if starred_only {
            conditions.push("e.starred = 1".to_string());
        }

        if let Some(cursor_ts) = before_updated_at {
            if let Some(cursor_id) = before_id {
                conditions.push(format!(
                    "(e.updated_at < ?{} OR (e.updated_at = ?{} AND e.id < ?{}))",
                    params_vec.len() + 1,
                    params_vec.len() + 2,
                    params_vec.len() + 3,
                ));
                params_vec.push(Box::new(cursor_ts.to_string()));
                params_vec.push(Box::new(cursor_ts.to_string()));
                params_vec.push(Box::new(cursor_id.to_string()));
            } else {
                conditions.push(format!("e.updated_at < ?{}", params_vec.len() + 1));
                params_vec.push(Box::new(cursor_ts.to_string()));
            }
        }

        if use_fts {
            if let Some(q) = search {
                conditions.push(format!("f.search_text MATCH ?{}", params_vec.len() + 1));
                params_vec.push(Box::new(q.to_string()));
            }
        }

        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };

        let fts_join = if use_fts {
            "JOIN entries_fts f ON f.rowid = e.rowid"
        } else {
            ""
        };

        if memory_search {
            // Encrypted search: stream rows and decrypt only the search text.
            // Count every match for `total`, but keep only the requested page's
            // ids before loading and decrypting those entries.
            let dek = dek.unwrap(); // safe: memory_search implies dek.is_some()
            let needle = search_term.as_deref().unwrap_or("");
            let query_sql = format!(
                "SELECT e.id, e.search_text
                 FROM entries e {} {}
                 ORDER BY e.updated_at DESC, e.id DESC",
                fts_join, where_clause,
            );

            let mut stmt = db.prepare(&query_sql)?;
            let param_refs: Vec<&dyn rusqlite::types::ToSql> =
                params_vec.iter().map(|p| p.as_ref()).collect();
            let mut rows = stmt.query(param_refs.as_slice())?;

            let start = effective_offset as u64;
            let limit = limit as u64;
            let mut total: u64 = 0;
            let mut page_ids: Vec<String> = Vec::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let stored_search: Option<String> = row.get(1)?;
                let Some(stored_search) = stored_search else {
                    continue;
                };
                let plain = match decrypt_optional_text(dek, Some(stored_search)) {
                    Ok(Some(plain)) => plain,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(
                            "Entry {} could not be decrypted during search; skipping it: {}",
                            id,
                            error
                        );
                        continue;
                    }
                };
                if contains_case_insensitive(&plain, needle) {
                    if total >= start && (page_ids.len() as u64) < limit {
                        page_ids.push(id);
                    }
                    total += 1;
                }
            }
            drop(rows);
            drop(stmt);

            let mut page = Vec::with_capacity(page_ids.len());
            let fetch_sql = format!("SELECT {} FROM entries WHERE id = ?1", ENTRY_SELECT_COLUMNS);
            let mut fetch = db.prepare(&fetch_sql)?;
            for id in page_ids {
                let mut entry = fetch.query_row(params![id], row_to_entry)?;
                let mut unreadable = false;
                if let Err(error) = decrypt_entry_text_fields(&mut entry, dek) {
                    tracing::warn!(
                        "Entry {} could not be decrypted during search; hiding its text: {}",
                        entry.id,
                        error
                    );
                    redact_unreadable_entry(&mut entry);
                    unreadable = true;
                }
                page.push(ListedEntry { entry, unreadable });
            }

            Ok((page, total))
        } else {
            // Normal path (plaintext FTS or no search)
            let unfiltered = content_type.is_none()
                && !starred_only
                && search.is_none()
                && before_updated_at.is_none();
            let total: u64 = if unfiltered {
                self.entry_count.load(Ordering::Relaxed)
            } else {
                let count_sql = format!(
                    "SELECT COUNT(*) FROM entries e {} {}",
                    fts_join, where_clause
                );
                let mut stmt = db.prepare(&count_sql)?;
                let param_refs: Vec<&dyn rusqlite::types::ToSql> =
                    params_vec.iter().map(|p| p.as_ref()).collect();
                stmt.query_row(param_refs.as_slice(), |row| row.get::<_, i64>(0))? as u64
            };

            let query_sql = format!(
                "SELECT {}
                 FROM entries e {} {}
                 ORDER BY e.updated_at DESC, e.id DESC
                 LIMIT ?{} OFFSET ?{}",
                ENTRY_SELECT_COLUMNS,
                fts_join,
                where_clause,
                params_vec.len() + 1,
                params_vec.len() + 2,
            );

            params_vec.push(Box::new(limit as i64));
            params_vec.push(Box::new(effective_offset as i64));

            let mut stmt = db.prepare(&query_sql)?;
            let param_refs: Vec<&dyn rusqlite::types::ToSql> =
                params_vec.iter().map(|p| p.as_ref()).collect();

            let entries = stmt
                .query_map(param_refs.as_slice(), row_to_entry)?
                .collect::<Result<Vec<_>, _>>()?;

            // Decrypt text_content if DEK is available. A row with unreadable
            // ciphertext keeps its metadata but has its text redacted, so one
            // damaged entry does not turn the whole list page into an error.
            let mut listed = Vec::with_capacity(entries.len());
            for mut entry in entries {
                let mut unreadable = false;
                if let Some(dek) = dek {
                    if let Err(error) = decrypt_entry_text_fields(&mut entry, dek) {
                        tracing::warn!(
                            "Entry {} could not be decrypted; hiding its text: {}",
                            entry.id,
                            error
                        );
                        redact_unreadable_entry(&mut entry);
                        unreadable = true;
                    }
                }
                listed.push(ListedEntry { entry, unreadable });
            }

            Ok((listed, total))
        }
    }

    /// Store a new blob atomically, or verify and repair an existing file at
    /// the content-addressed path.
    fn store_blob(&self, bytes: &[u8], hash: &str, dek: Option<&[u8; 32]>) -> anyhow::Result<()> {
        let _blob_guard = self.blob_lock.lock().unwrap();
        let path = self.blob_dir.join(hash);
        if path.exists() {
            if let Ok(existing) = std::fs::read(&path) {
                let valid = match dek {
                    Some(dek) => {
                        crypto::is_encrypted_blob(&existing)
                            && crypto::decrypt_blob(dek, &existing).is_ok_and(|plain| {
                                plain.len() == bytes.len() && hash_bytes(&plain) == hash
                            })
                    }
                    None => {
                        !crypto::is_encrypted_blob(&existing)
                            && existing.len() == bytes.len()
                            && hash_bytes(&existing) == hash
                    }
                };
                if valid {
                    return Ok(());
                }
            }
        }

        let stored = match dek {
            Some(dek) => crypto::encrypt_blob(dek, bytes)?,
            None => bytes.to_vec(),
        };
        write_file_atomic(&self.blob_dir, hash, &stored)
    }

    /// True until both the rows/search-index cleanup and the blob scan have
    /// completed under the current password.
    pub fn encryption_migration_needed(&self) -> bool {
        !self.rows_encrypted.load(Ordering::SeqCst) || !self.blobs_encrypted.load(Ordering::SeqCst)
    }

    pub fn encryption_migration_complete(&self) -> bool {
        self.rows_encrypted.load(Ordering::SeqCst) && self.blobs_encrypted.load(Ordering::SeqCst)
    }

    /// Claim this process's one automatic background migration attempt.
    /// Returns true only for the first caller while work is still needed.
    pub fn claim_encryption_migration(&self) -> bool {
        if !self.encryption_migration_needed() {
            return false;
        }
        !self.migration_attempted.swap(true, Ordering::SeqCst)
    }

    fn set_version_marker(&self, key: &str) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO metadata (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key],
        )?;
        Ok(())
    }

    /// Run whichever parts of the encrypted-storage maintenance are not done.
    /// Every step is idempotent, so a crash at any point is repaired by the
    /// next run. A failure in one part is logged and left undone for the next
    /// start instead of failing requests.
    pub fn run_encryption_migration(&self, dek: &[u8; 32]) -> anyhow::Result<()> {
        let _guard = self.migration_lock.lock().unwrap();

        if !self.rows_encrypted.load(Ordering::SeqCst) {
            let mut rows_ok = true;
            if let Err(error) = self.encrypt_all_entries(dek) {
                tracing::warn!(
                    "Encryption migration could not encrypt all entries; will retry after the next start: {}",
                    error
                );
                rows_ok = false;
            }
            if rows_ok {
                if let Err(error) = self.cleanup_encrypted_storage() {
                    tracing::warn!(
                        "Could not compact the encrypted database yet (VACUUM needs roughly the database size in free space); will retry after the next start: {}",
                        error
                    );
                    rows_ok = false;
                }
            }
            if rows_ok {
                match self.set_version_marker(ENCRYPTED_ROWS_VERSION_KEY) {
                    Ok(()) => self.rows_encrypted.store(true, Ordering::SeqCst),
                    Err(error) => tracing::warn!(
                        "Could not record the encrypted rows version; will retry after the next start: {}",
                        error
                    ),
                }
            }
        }

        if !self.blobs_encrypted.load(Ordering::SeqCst) {
            match self.encrypt_all_blobs(dek) {
                Ok(0) => match self.set_version_marker(ENCRYPTED_BLOBS_VERSION_KEY) {
                    Ok(()) => self.blobs_encrypted.store(true, Ordering::SeqCst),
                    Err(error) => tracing::warn!(
                        "Could not record the encrypted blobs version; will retry after the next start: {}",
                        error
                    ),
                },
                Ok(failed) => tracing::warn!(
                    "Encryption migration could not read or replace {} blob file(s); will retry after the next start",
                    failed
                ),
                Err(error) => tracing::warn!(
                    "Encryption migration could not scan blobs; will retry after the next start: {}",
                    error
                ),
            }
        }

        Ok(())
    }

    fn checkpoint_truncate(db: &Connection) -> anyhow::Result<()> {
        let (busy, _, _): (i64, i64, i64) =
            db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        if busy != 0 {
            anyhow::bail!("WAL checkpoint was busy");
        }
        Ok(())
    }

    /// Rebuild the search index, VACUUM away plaintext free pages and old
    /// index contents, and truncate the WAL. VACUUM needs free disk space
    /// roughly equal to the database file; on failure the caller leaves the
    /// rows version missing and keeps serving.
    fn cleanup_encrypted_storage(&self) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        rebuild_entries_fts(&db)?;
        // Flush and truncate the WAL before and after VACUUM so old plaintext
        // frames are not copied back into the main database by a checkpoint.
        Self::checkpoint_truncate(&db)?;
        db.execute_batch("VACUUM;")?;
        Self::checkpoint_truncate(&db)?;
        Ok(())
    }

    pub fn update_entry_starred(&self, id: &str, starred: bool) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let now = Utc::now();
        let rows = db.execute(
            "UPDATE entries SET starred = ?1, updated_at = ?2 WHERE id = ?3",
            params![starred as i32, now.to_rfc3339(), id],
        )?;
        Ok(rows > 0)
    }

    pub fn delete_entry(&self, id: &str) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let (deleted, blob_hash) = self.delete_entry_in(&tx, id)?;
        tx.commit()?;
        if deleted {
            self.entry_count.fetch_sub(1, Ordering::Relaxed);
        }
        self.remove_unreferenced_blob(&db, blob_hash.as_deref())?;
        Ok(deleted)
    }

    fn delete_entry_in(&self, db: &Connection, id: &str) -> anyhow::Result<(bool, Option<String>)> {
        // Payload deletion and the trigger's retained generation commit together.
        let blob_hash: Option<String> = db
            .query_row(
                "SELECT blob_hash FROM entries WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();

        let rows = db.execute("DELETE FROM entries WHERE id = ?1", params![id])?;
        Ok((rows > 0, blob_hash))
    }

    fn remove_unreferenced_blob(&self, db: &Connection, hash: Option<&str>) -> anyhow::Result<()> {
        // Reclaim only after commit, holding the same lock as blob creation.
        if let Some(hash) = hash {
            let count: i64 = db.query_row(
                "SELECT COUNT(*) FROM entries WHERE blob_hash = ?1",
                params![hash],
                |row| row.get(0),
            )?;
            if count == 0 {
                let _blob_guard = self.blob_lock.lock().unwrap();
                let blob_path = self.blob_dir.join(hash);
                let _ = std::fs::remove_file(blob_path);
            }
        }

        Ok(())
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

    pub fn count_entries(&self) -> anyhow::Result<u64> {
        Ok(self.entry_count.load(Ordering::Relaxed))
    }

    // -----------------------------------------------------------------------
    // Migration: encrypt existing plaintext data
    // -----------------------------------------------------------------------

    /// Encrypt all existing unencrypted text flavor values in place.
    ///
    /// One transaction per 500-row batch releases the database mutex between
    /// batches so other requests keep being answered; a crash rolls back only
    /// the current batch and the migration resumes idempotently.
    pub fn encrypt_all_entries(&self, dek: &[u8; 32]) -> anyhow::Result<()> {
        let mut last_id = String::new();
        loop {
            let (batch_len, batch_last) = {
                let db = self.db.lock().unwrap();
                let tx = db.unchecked_transaction()?;
                let rows: Vec<StoredTextFields> = {
                    let mut stmt = tx.prepare(
                        "SELECT id, text_content, text_plain, text_html, text_rtf, search_text
                         FROM entries
                         WHERE id > ?1
                         ORDER BY id
                         LIMIT ?2",
                    )?;
                    let rows = stmt
                        .query_map(params![last_id, MIGRATION_BATCH_ROWS], |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                            ))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    rows
                };

                if rows.is_empty() {
                    break;
                }
                let batch_len = rows.len();
                let mut batch_last = String::new();

                for (id, text_content, text_plain, text_html, text_rtf, search_text) in rows {
                    batch_last = id.clone();
                    let (text_content, changed1) = migrate_text_field(dek, text_content)?;
                    let (text_plain, changed2) = migrate_text_field(dek, text_plain)?;
                    let (text_html, changed3) = migrate_text_field(dek, text_html)?;
                    let (text_rtf, changed4) = migrate_text_field(dek, text_rtf)?;
                    let (search_text, changed5) = migrate_text_field(dek, search_text)?;

                    if changed1 || changed2 || changed3 || changed4 || changed5 {
                        tx.execute(
                            "UPDATE entries
                             SET text_content = ?1,
                                 text_plain = ?2,
                                 text_html = ?3,
                                 text_rtf = ?4,
                                 search_text = ?5
                             WHERE id = ?6",
                            params![
                                text_content,
                                text_plain,
                                text_html,
                                text_rtf,
                                search_text,
                                id
                            ],
                        )?;
                    }
                }
                tx.commit()?;
                (batch_len, batch_last)
            };

            last_id = batch_last;
            if batch_len < MIGRATION_BATCH_ROWS as usize {
                break;
            }
        }
        Ok(())
    }

    /// Encrypt all existing unencrypted blob files, replacing each file
    /// atomically. Returns the number of files that could not be read or
    /// written; they stay as they were and the caller retries later.
    pub fn encrypt_all_blobs(&self, dek: &[u8; 32]) -> anyhow::Result<usize> {
        let entries = std::fs::read_dir(&self.blob_dir)?;
        let mut failed = 0usize;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::debug!("Could not read a blob directory entry: {}", error);
                    failed += 1;
                    continue;
                }
            };
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let file_name_os = entry.file_name();
            let file_name = file_name_os.to_string_lossy();
            if file_name.starts_with('.') {
                continue;
            }

            let _blob_guard = self.blob_lock.lock().unwrap();
            let data = match std::fs::read(&path) {
                Ok(data) => data,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    tracing::debug!(
                        "Could not read blob {} during migration: {}",
                        file_name,
                        error
                    );
                    failed += 1;
                    continue;
                }
            };

            // A file name is the SHA-256 of the plaintext, so a match proves
            // it is plaintext even when the bytes begin with the ENCB magic.
            // Magic without that match is ciphertext (possibly under an
            // earlier key) and must not be wrapped a second time.
            let plaintext = if !crypto::is_encrypted_blob(&data) {
                true
            } else {
                hash_bytes(&data) == file_name
            };
            if !plaintext {
                continue;
            }

            let encrypted = match crypto::encrypt_blob(dek, &data) {
                Ok(encrypted) => encrypted,
                Err(error) => {
                    tracing::debug!(
                        "Could not encrypt blob {} during migration: {}",
                        file_name,
                        error
                    );
                    failed += 1;
                    continue;
                }
            };
            if let Err(error) = write_file_atomic(&self.blob_dir, &file_name, &encrypted) {
                tracing::debug!(
                    "Could not replace blob {} during migration: {}",
                    file_name,
                    error
                );
                failed += 1;
            }
        }
        Ok(failed)
    }
}

/// Helper: parse a SQLite row into a ClipboardEntry.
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

    Ok(ClipboardEntry {
        id: row.get(0)?,
        content_type,
        text_content: legacy_text_content.or_else(|| flavors.to_legacy_text_content(content_type)),
        blob_hash: row.get(6)?,
        blob_size: row.get::<_, Option<i64>>(7)?.map(|s| s as u64),
        source_app: row.get(8)?,
        flavors,
        starred: row.get::<_, i32>(9)? != 0,
        sensitive: row.get::<_, i32>(10)? != 0,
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

#[cfg(test)]
mod file_clip_tests {
    use super::*;

    const DEK: [u8; 32] = [12; 32];

    fn add_file(storage: &Storage, paths: &[&str]) -> String {
        let flavors = ClipboardFlavors {
            file_list: Some(paths.iter().map(|path| path.to_string()).collect()),
            ..Default::default()
        };
        let hash = flavors.payload_hash(ContentType::File, None);
        storage
            .create_entry(
                ContentType::File,
                &flavors,
                None,
                None,
                None,
                &hash,
                Some(&DEK),
            )
            .unwrap()
            .0
            .id
    }

    #[test]
    fn encrypted_file_clip_names_survive_decryption_in_single_list_and_search() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let paths = ["/tmp/My Report.pdf", "/tmp/Prüfung.docx"];
        let id = add_file(&storage, &paths);

        let raw: String = Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .query_row(
                "SELECT text_content FROM entries WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            raw.starts_with("ENC:1:"),
            "file names must be stored encrypted"
        );

        let single = storage.get_entry(&id, Some(&DEK)).unwrap().unwrap();
        assert_eq!(
            single.text_content.as_deref(),
            Some("/tmp/My Report.pdf\n/tmp/Prüfung.docx")
        );
        assert_eq!(
            single.flavors.file_list,
            Some(vec![
                "/tmp/My Report.pdf".to_string(),
                "/tmp/Prüfung.docx".to_string()
            ])
        );
        assert!(!single.sensitive);

        let (listed, total) = storage
            .list_entries(
                10,
                0,
                None,
                None,
                Some(ContentType::File),
                false,
                None,
                Some(&DEK),
            )
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(listed[0].flavors.file_list, single.flavors.file_list);

        for term in ["Prüfung", "My Report"] {
            let (found, total) = storage
                .list_entries(10, 0, None, None, None, false, Some(term), Some(&DEK))
                .unwrap();
            assert_eq!(total, 1, "search for {term:?}");
            assert_eq!(found[0].id, id);
            assert_eq!(found[0].flavors.file_list, single.flavors.file_list);
        }
    }

    #[test]
    fn file_clip_sensitivity_comes_from_decrypted_names() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let paths = ["/tmp/AKIAIOSFODNN7EXAMPLE.txt", "/tmp/Prüfung.docx"];
        let id = add_file(&storage, &paths);
        Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .execute(
                "UPDATE entries SET sensitive = 0 WHERE id = ?1",
                params![id],
            )
            .unwrap();

        let single = storage.get_entry(&id, Some(&DEK)).unwrap().unwrap();
        assert!(single.sensitive);
        assert_eq!(
            single.flavors.file_list,
            Some(vec![
                "/tmp/AKIAIOSFODNN7EXAMPLE.txt".to_string(),
                "/tmp/Prüfung.docx".to_string()
            ])
        );
    }
}

#[cfg(test)]
mod crash_safety_tests {
    use super::*;
    use copywraith_core::content::{bytes_to_base64, is_valid_hash};

    fn test_dek() -> [u8; 32] {
        [0x5a; 32]
    }

    fn text_entry(storage: &Storage, text: &str, hash: &str, dek: Option<&[u8; 32]>) -> String {
        let flavors = ClipboardFlavors {
            text_plain: Some(text.to_string()),
            ..Default::default()
        };
        storage
            .create_entry(ContentType::Text, &flavors, None, None, None, hash, dek)
            .unwrap()
            .0
            .id
    }

    fn blob_entry(storage: &Storage, bytes: &[u8], hash: &str, dek: Option<&[u8; 32]>) -> String {
        let flavors = ClipboardFlavors::default();
        storage
            .create_entry(
                ContentType::Image,
                &flavors,
                Some(&bytes_to_base64(bytes)),
                None,
                None,
                hash,
                dek,
            )
            .unwrap()
            .0
            .id
    }

    #[test]
    fn duplicate_upload_repairs_missing_or_damaged_blob() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let bytes = b"replacement";
        let hash = hash_bytes(bytes);
        let dek = test_dek();
        let id = blob_entry(&storage, bytes, &hash, Some(&dek));
        let path = dir.path().join("blobs").join(&hash);
        for missing in [false, true] {
            if missing {
                std::fs::remove_file(&path).unwrap();
            } else {
                std::fs::write(&path, b"bad").unwrap();
            }
            assert_eq!(blob_entry(&storage, bytes, &hash, Some(&dek)), id);
            let stored = std::fs::read(&path).unwrap();
            assert_eq!(crypto::decrypt_blob(&dek, &stored).unwrap(), bytes);
        }
    }

    #[test]
    fn encrypted_legacy_markup_is_rekeyed_before_inserting_plain_source() {
        let dir = tempfile::tempdir().unwrap();
        let db = Storage::new(dir.path()).unwrap();
        let dek = test_dek();
        let source = "<b>hello</b>";
        let html = ClipboardFlavors::from_legacy(ContentType::Html, Some(source));
        let legacy = copywraith_core::content::hash_text(source);
        let typed = html.payload_hash(ContentType::Html, None);
        let (old, _) = db
            .create_entry(
                ContentType::Html,
                &html,
                None,
                None,
                Some(true),
                &typed,
                Some(&dek),
            )
            .unwrap();
        db.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET content_hash = ?1 WHERE id = ?2",
                params![legacy, old.id],
            )
            .unwrap();
        let text_id = text_entry(&db, source, &legacy, Some(&dek));
        assert_ne!(text_id, old.id);
        let (same, created) = db
            .create_entry(
                ContentType::Html,
                &html,
                None,
                None,
                None,
                &typed,
                Some(&dek),
            )
            .unwrap();
        assert!(!created && same.starred);
        assert_eq!(old.id, same.id);
    }

    #[test]
    fn failed_duplicate_preserves_star_and_time() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let dek = test_dek();
        let id = text_entry(&storage, "protected", "same", Some(&dek));
        let before = storage.get_entry(&id, Some(&dek)).unwrap().unwrap();
        assert!(storage
            .create_entry(
                ContentType::Text,
                &ClipboardFlavors::default(),
                None,
                None,
                Some(true),
                "same",
                Some(&[7; 32])
            )
            .is_err());
        let after = storage.get_entry(&id, Some(&dek)).unwrap().unwrap();
        assert_eq!(
            (after.starred, after.updated_at),
            (before.starred, before.updated_at)
        );
    }

    #[test]
    fn new_blobs_encrypt_plaintext_that_has_the_envelope_magic() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let dek = test_dek();

        let blob = b"ENCB this is ordinary binary data, not an encrypted blob";
        let blob_id = blob_entry(&storage, blob, "prefix-blob-hash", Some(&dek));
        let blob_hash = storage
            .get_entry(&blob_id, Some(&dek))
            .unwrap()
            .unwrap()
            .blob_hash
            .unwrap();
        assert!(is_valid_hash(&blob_hash));
        let stored = std::fs::read(dir.path().join("blobs").join(&blob_hash)).unwrap();
        assert!(crypto::is_encrypted_blob(&stored));
        assert_eq!(crypto::decrypt_blob(&dek, &stored).unwrap(), blob);
    }

    #[test]
    fn an_unreadable_entry_is_redacted_instead_of_failing_the_list_page() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let dek = test_dek();
        let good_id = text_entry(&storage, "readable neighbour", "good-hash", Some(&dek));
        let bad_id = text_entry(&storage, "damaged row", "bad-hash", Some(&dek));

        let bad_ciphertext = format!("ENC:1:{}", bytes_to_base64(&[0u8; 64]));
        Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .execute(
                "UPDATE entries
                 SET text_content = ?1, text_plain = ?1, search_text = ?1
                 WHERE id = ?2",
                params![bad_ciphertext, bad_id],
            )
            .unwrap();

        let (entries, total) = storage
            .list_entries_checked(50, 0, None, None, None, false, None, Some(&dek))
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(entries.len(), 2);
        let bad = entries
            .iter()
            .find(|listed| listed.entry.id == bad_id)
            .unwrap();
        assert_eq!(bad.entry.text_content, None);
        assert!(bad.entry.flavors.is_empty());
        assert!(bad.entry.sensitive);
        assert!(bad.unreadable);
        let good = entries
            .iter()
            .find(|listed| listed.entry.id == good_id)
            .unwrap();
        assert_eq!(
            good.entry.text_content.as_deref(),
            Some("readable neighbour")
        );
        assert!(!good.entry.sensitive);
        assert!(!good.unreadable);

        // The single-entry fetch still reports the corruption instead of
        // pretending the row is empty.
        assert!(storage.get_entry(&bad_id, Some(&dek)).is_err());
    }

    #[test]
    fn migration_does_not_rewrap_ciphertext_from_an_earlier_key() {
        let dir = tempfile::tempdir().unwrap();
        let old_dek = [3u8; 32];
        let new_dek = [4u8; 32];
        let storage = Storage::new(dir.path()).unwrap();
        let text = "secret kept under the earlier key";
        let text_id = text_entry(&storage, text, "earlier-key-text", Some(&old_dek));
        let blob = b"blob kept under the earlier key";
        let blob_id = blob_entry(&storage, blob, "earlier-key-blob", Some(&old_dek));
        let blob_hash = storage
            .get_entry(&blob_id, Some(&old_dek))
            .unwrap()
            .unwrap()
            .blob_hash
            .unwrap();

        let raw_text_before: String = Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .query_row(
                "SELECT text_content FROM entries WHERE id = ?1",
                params![text_id],
                |row| row.get(0),
            )
            .unwrap();
        let raw_blob_before = std::fs::read(dir.path().join("blobs").join(&blob_hash)).unwrap();

        assert!(storage.encryption_migration_needed());
        assert!(storage.claim_encryption_migration());
        storage.run_encryption_migration(&new_dek).unwrap();
        assert!(storage.encryption_migration_complete());

        let raw_text_after: String = Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .query_row(
                "SELECT text_content FROM entries WHERE id = ?1",
                params![text_id],
                |row| row.get(0),
            )
            .unwrap();
        let raw_blob_after = std::fs::read(dir.path().join("blobs").join(&blob_hash)).unwrap();
        assert_eq!(raw_text_after, raw_text_before);
        assert_eq!(raw_blob_after, raw_blob_before);
        // Still readable with the key that wrote it, not double-wrapped.
        assert_eq!(
            crypto::decrypt_text(&old_dek, &raw_text_after).unwrap(),
            text
        );
        assert_eq!(
            crypto::decrypt_blob(&old_dek, &raw_blob_after).unwrap(),
            blob
        );
    }

    #[test]
    fn migration_removes_plaintext_from_database_search_index_and_wal() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let markers: Vec<String> = (0..40)
            .map(|index| format!("cleartext-marker-{index:04}-ABCDEFGHIJKLMNOPQRSTUV"))
            .collect();
        let mut ids = Vec::new();
        for marker in &markers {
            ids.push(text_entry(
                &storage,
                marker,
                &hash_bytes(marker.as_bytes()),
                None,
            ));
        }
        assert!(storage.claim_encryption_migration());
        storage.run_encryption_migration(&test_dek()).unwrap();
        assert!(storage.encryption_migration_complete());

        let assert_no_plaintext = || {
            for name in ["copywraith.db", "copywraith.db-wal", "copywraith.db-shm"] {
                let path = dir.path().join(name);
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                for marker in &markers {
                    assert!(
                        !bytes
                            .windows(marker.len())
                            .any(|window| window == marker.as_bytes()),
                        "{} still contains plaintext marker {:?}",
                        name,
                        marker
                    );
                }
            }
        };
        assert_no_plaintext();

        // Later updates and deletes only write or remove ciphertext.
        storage.update_entry_starred(&ids[0], true).unwrap();
        storage.delete_entry(&ids[1]).unwrap();
        assert_no_plaintext();
    }

    #[cfg(unix)]
    #[test]
    fn migration_skips_an_unreadable_blob_and_retries_on_the_next_start() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let first = b"first readable blob";
        let second = b"second blob that is unreadable for now";
        blob_entry(&storage, first, "first-unreadable-test", None);
        blob_entry(&storage, second, "second-unreadable-test", None);
        let first_path = dir.path().join("blobs").join(hash_bytes(first));
        let second_path = dir.path().join("blobs").join(hash_bytes(second));
        std::fs::set_permissions(&second_path, std::fs::Permissions::from_mode(0o000)).unwrap();

        let dek = test_dek();
        assert!(storage.claim_encryption_migration());
        assert!(!storage.claim_encryption_migration());
        storage.run_encryption_migration(&dek).unwrap();
        // Rows are done; the unreadable blob keeps the blobs marker missing.
        assert!(storage.encryption_migration_needed());
        assert!(!storage.encryption_migration_complete());
        let stored_first = std::fs::read(&first_path).unwrap();
        assert!(crypto::is_encrypted_blob(&stored_first));
        assert_eq!(crypto::decrypt_blob(&dek, &stored_first).unwrap(), first);
        // Reads still work while a blob is pending.
        let (entries, _) = storage
            .list_entries(50, 0, None, None, None, false, None, Some(&dek))
            .unwrap();
        assert_eq!(entries.len(), 2);
        drop(storage);

        std::fs::set_permissions(&second_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        assert!(storage.encryption_migration_needed());
        assert!(storage.claim_encryption_migration());
        storage.run_encryption_migration(&dek).unwrap();
        assert!(storage.encryption_migration_complete());
        let stored_second = std::fs::read(&second_path).unwrap();
        assert!(crypto::is_encrypted_blob(&stored_second));
        assert_eq!(crypto::decrypt_blob(&dek, &stored_second).unwrap(), second);
    }

    #[test]
    fn crash_after_each_migration_step_is_idempotent() {
        let dek = test_dek();
        let text = "plain text surviving a crash";
        let blob = b"plain blob surviving a crash";

        // Crash after row batches but before the search-index cleanup/VACUUM.
        {
            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::new(dir.path()).unwrap();
            let id = text_entry(&storage, text, "crash-row-text", None);
            blob_entry(&storage, blob, "crash-row-blob", None);
            storage.encrypt_all_entries(&dek).unwrap();
            drop(storage);

            let storage = Storage::new(dir.path()).unwrap();
            assert!(storage.encryption_migration_needed());
            assert!(storage.claim_encryption_migration());
            storage.run_encryption_migration(&dek).unwrap();
            assert!(storage.encryption_migration_complete());
            assert_eq!(
                storage
                    .get_entry(&id, Some(&dek))
                    .unwrap()
                    .unwrap()
                    .text_content
                    .as_deref(),
                Some(text)
            );
        }

        // Crash after VACUUM/WAL cleanup but before the rows marker is written.
        {
            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::new(dir.path()).unwrap();
            let id = text_entry(&storage, text, "crash-clean-text", None);
            blob_entry(&storage, blob, "crash-clean-blob", None);
            storage.encrypt_all_entries(&dek).unwrap();
            storage.cleanup_encrypted_storage().unwrap();
            drop(storage);

            let storage = Storage::new(dir.path()).unwrap();
            assert!(storage.encryption_migration_needed());
            assert!(storage.claim_encryption_migration());
            storage.run_encryption_migration(&dek).unwrap();
            assert!(storage.encryption_migration_complete());
            assert_eq!(
                storage
                    .get_entry(&id, Some(&dek))
                    .unwrap()
                    .unwrap()
                    .text_content
                    .as_deref(),
                Some(text)
            );
        }

        // Crash after blobs were encrypted but before the blobs marker.
        {
            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::new(dir.path()).unwrap();
            let id = blob_entry(&storage, blob, "crash-blob-blob", None);
            assert_eq!(storage.encrypt_all_blobs(&dek).unwrap(), 0);
            drop(storage);

            let storage = Storage::new(dir.path()).unwrap();
            assert!(storage.encryption_migration_needed());
            assert!(storage.claim_encryption_migration());
            storage.run_encryption_migration(&dek).unwrap();
            assert!(storage.encryption_migration_complete());
            let hash = storage
                .get_entry(&id, Some(&dek))
                .unwrap()
                .unwrap()
                .blob_hash
                .unwrap();
            let stored = storage.get_blob(&hash).unwrap().unwrap();
            assert_eq!(crypto::decrypt_blob(&dek, &stored).unwrap(), blob);
        }
    }

    #[test]
    fn a_second_start_after_migration_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let dek = test_dek();
        let storage = Storage::new(dir.path()).unwrap();
        text_entry(&storage, "done already", "second-start-hash", None);
        assert!(storage.claim_encryption_migration());
        storage.run_encryption_migration(&dek).unwrap();
        assert!(storage.encryption_migration_complete());
        drop(storage);

        let db_path = dir.path().join("copywraith.db");
        let modified_before = std::fs::metadata(&db_path).unwrap().modified().unwrap();
        let reopened = Storage::new(dir.path()).unwrap();
        assert!(!reopened.encryption_migration_needed());
        assert!(!reopened.claim_encryption_migration());
        reopened.run_encryption_migration(&dek).unwrap();
        let modified_after = std::fs::metadata(&db_path).unwrap().modified().unwrap();
        assert_eq!(modified_after, modified_before);
    }

    #[test]
    fn a_truncated_blob_at_the_final_path_is_detected_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let bytes = b"the original picture payload for this hash";
        let hash = hash_bytes(bytes);
        blob_entry(&storage, bytes, "first-blob-entry", None);
        let blob_path = dir.path().join("blobs").join(&hash);
        assert_eq!(std::fs::read(&blob_path).unwrap(), bytes);

        std::fs::write(&blob_path, b"partial").unwrap();
        // A second entry referencing the same blob bytes reaches store_blob
        // even though the first row is different.
        blob_entry(&storage, bytes, "second-blob-entry", None);
        assert_eq!(std::fs::read(&blob_path).unwrap(), bytes);
    }

    #[test]
    fn migration_encrypts_prefixed_plaintext_and_resumes_after_a_partial_crash() {
        let dir = tempfile::tempdir().unwrap();
        let dek = test_dek();
        let plain_text = "ordinary plain clipboard text";
        let prefixed_text = "ENC:1:literal text copied by a user";
        let plain_blob = b"ordinary plain blob";
        let magic_blob = b"ENCB plaintext blob beginning with the magic bytes";

        let (plain_id, prefixed_id, blob_id) = {
            let storage = Storage::new(dir.path()).unwrap();
            let plain_id = text_entry(&storage, plain_text, "plain-hash", None);
            let prefixed_id = text_entry(&storage, prefixed_text, "prefixed-hash", None);
            let blob_id = blob_entry(&storage, magic_blob, "magic-blob-hash", None);
            let _ = blob_entry(&storage, plain_blob, "plain-blob-hash", None);
            (plain_id, prefixed_id, blob_id)
        };

        // Interrupted after rows were encrypted and before cleanup/blobs.
        let storage = Storage::new(dir.path()).unwrap();
        storage.encrypt_all_entries(&dek).unwrap();
        assert!(storage.encryption_migration_needed());
        drop(storage);

        let storage = Storage::new(dir.path()).unwrap();
        assert!(storage.claim_encryption_migration());
        storage.run_encryption_migration(&dek).unwrap();
        assert!(storage.encryption_migration_complete());
        assert!(!storage.encryption_migration_needed());

        assert_eq!(
            storage
                .get_entry(&plain_id, Some(&dek))
                .unwrap()
                .unwrap()
                .text_content
                .as_deref(),
            Some(plain_text)
        );
        assert_eq!(
            storage
                .get_entry(&prefixed_id, Some(&dek))
                .unwrap()
                .unwrap()
                .text_content
                .as_deref(),
            Some(prefixed_text)
        );

        let entry = storage.get_entry(&blob_id, Some(&dek)).unwrap().unwrap();
        let stored = storage
            .get_blob(&entry.blob_hash.unwrap())
            .unwrap()
            .unwrap();
        assert!(crypto::is_encrypted_blob(&stored));
        assert_eq!(crypto::decrypt_blob(&dek, &stored).unwrap(), magic_blob);

        // Both plaintext blobs on disk were encrypted, including the one that
        // happened to start with ENCB.
        let conn = Connection::open(dir.path().join("copywraith.db")).unwrap();
        let mut stmt = conn
            .prepare("SELECT text_content, text_plain FROM entries")
            .unwrap();
        let rows: Vec<(Option<String>, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (text_content, text_plain) in rows {
            for value in [text_content, text_plain].into_iter().flatten() {
                assert!(crypto::is_encrypted_text(&value));
                assert!(crypto::decrypt_text(&dek, &value).is_ok());
            }
        }
        drop(stmt);

        let blob_dir = dir.path().join("blobs");
        for item in std::fs::read_dir(&blob_dir).unwrap() {
            let path = item.unwrap().path();
            let data = std::fs::read(&path).unwrap();
            assert!(crypto::is_encrypted_blob(&data), "{}", path.display());
            assert!(crypto::decrypt_blob(&dek, &data).is_ok());
        }
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn the_flavor_backfill_runs_once_per_database() {
        let dir = tempfile::tempdir().unwrap();
        let flavors = ClipboardFlavors {
            text_plain: Some("copied once".into()),
            ..Default::default()
        };
        let (entry, _) = Storage::new(dir.path())
            .unwrap()
            .create_entry(ContentType::Text, &flavors, None, None, None, "hash", None)
            .unwrap();

        // Make the row differ from what the backfill would compute, as every
        // encrypted row does, then restart.
        Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .execute(
                "UPDATE entries SET search_text = 'left alone' WHERE id = ?1",
                params![entry.id],
            )
            .unwrap();
        drop(Storage::new(dir.path()).unwrap());

        let search_text: String = Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .query_row(
                "SELECT search_text FROM entries WHERE id = ?1",
                params![entry.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(search_text, "left alone");

        // The first open ran the backfill and recorded it.
        let marker: String = Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .query_row(
                "SELECT value FROM metadata WHERE key = ?1",
                params![FLAVOR_BACKFILL_VERSION_KEY],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marker, FLAVOR_BACKFILL_VERSION.to_string());
    }

    #[test]
    fn migration_preserves_existing_sensitive_flags() {
        let legacy: ClipboardEntry =
            serde_json::from_str(include_str!("../tests/fixtures/entry.json")).unwrap();

        for sensitive in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("copywraith.db");
            std::fs::write(&path, include_bytes!("../tests/fixtures/legacy.db")).unwrap();
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("ALTER TABLE entries ADD COLUMN sensitive INTEGER DEFAULT 0;")
                .unwrap();
            conn.execute(
                "UPDATE entries SET sensitive = ?1 WHERE id = ?2",
                params![sensitive as i32, legacy.id],
            )
            .unwrap();
            drop(conn);

            // Stored classifications survive migrations and repeated opens.
            for _ in 0..2 {
                let storage = Storage::new(dir.path()).unwrap();
                let old = storage.get_entry(&legacy.id, None).unwrap().unwrap();
                assert_eq!(old.sensitive, sensitive);
            }
        }
    }

    #[test]
    fn legacy_database_upgrade_preserves_identifiers() {
        let dir = tempfile::tempdir().unwrap();
        // A real rusqlite 0.32 database lacking flavor/sensitive columns.
        std::fs::write(
            dir.path().join("copywraith.db"),
            include_bytes!("../tests/fixtures/legacy.db"),
        )
        .unwrap();
        let legacy: ClipboardEntry =
            serde_json::from_str(include_str!("../tests/fixtures/entry.json")).unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let row = storage.get_entry(&legacy.id, None).unwrap().unwrap();
        assert_eq!(row.id, legacy.id);
        assert_eq!(row.flavors.text_plain.as_deref(), Some("legacy row"));
        assert_eq!(row.starred, legacy.starred);
        assert!(!row.sensitive);
        let id: Ulid = row.id.parse().unwrap();
        assert_eq!(
            serde_json::from_str::<Ulid>(&serde_json::to_string(&id).unwrap()).unwrap(),
            id
        );
        let flavors = ClipboardFlavors {
            text_plain: Some("new row".into()),
            ..Default::default()
        };
        let (new, _) = storage
            .create_entry(
                ContentType::Text,
                &flavors,
                None,
                None,
                None,
                "new-hash",
                None,
            )
            .unwrap();
        assert_ne!(new.id, legacy.id);
        assert!(new.id.parse::<Ulid>().is_ok());
        drop(storage);
        let reopened = Storage::new(dir.path()).unwrap();
        assert_eq!(reopened.count_entries().unwrap(), 2);
        assert_eq!(
            reopened.get_entry(&new.id, None).unwrap().unwrap().id,
            new.id
        );
        let old = reopened.get_entry(&legacy.id, None).unwrap().unwrap();
        assert_eq!(old.id, legacy.id);
        assert!(!old.sensitive);
    }
}

#[cfg(test)]
mod encryption_tests {
    use super::*;

    const DEK: [u8; 32] = [7; 32];

    fn storage() -> (tempfile::TempDir, Storage) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        (dir, storage)
    }

    fn add(storage: &Storage, text: &str, dek: Option<&[u8; 32]>) -> String {
        let flavors = ClipboardFlavors {
            text_plain: Some(text.into()),
            ..Default::default()
        };
        let hash = hash_bytes(text.as_bytes());
        let (entry, _) = storage
            .create_entry(ContentType::Text, &flavors, None, None, None, &hash, dek)
            .unwrap();
        entry.id
    }

    fn texts(storage: &Storage, search: Option<&str>) -> Vec<String> {
        let (entries, _) = storage
            .list_entries(50, 0, None, None, None, false, search, Some(&DEK))
            .unwrap();
        let mut texts: Vec<String> = entries
            .iter()
            .filter_map(ClipboardEntry::best_plain_text)
            .collect();
        texts.sort();
        texts
    }

    fn stored_text(storage: &Storage, id: &str) -> String {
        let db = storage.db.lock().unwrap();
        db.query_row(
            "SELECT text_plain FROM entries WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn copied_text_that_looks_encrypted_is_encrypted_like_any_other() {
        let (_dir, storage) = storage();
        // A copied database value, or a line from the documentation.
        let from_elsewhere = crypto::encrypt_text(&[9; 32], "not ours").unwrap();
        let copied = ["ENC:1:hello", from_elsewhere.as_str(), "plain"];

        for text in copied {
            let id = add(&storage, text, Some(&DEK));
            assert_ne!(stored_text(&storage, &id), text, "stored readable");
        }

        assert_eq!(texts(&storage, None).len(), copied.len());
        assert_eq!(texts(&storage, Some("enc:1:hello")), ["ENC:1:hello"]);
    }

    #[test]
    fn setting_a_password_encrypts_text_that_looks_encrypted() {
        let (_dir, storage) = storage();
        let id = add(&storage, "ENC:1:hello", None);

        storage.encrypt_all_entries(&DEK).unwrap();

        assert_ne!(stored_text(&storage, &id), "ENC:1:hello");
        assert_eq!(texts(&storage, None), ["ENC:1:hello"]);
    }

    #[test]
    fn a_row_already_stored_readable_does_not_block_the_list() {
        let (_dir, storage) = storage();
        add(&storage, "ENC:1:hello", None);
        add(&storage, "plain", Some(&DEK));

        assert_eq!(texts(&storage, None), ["ENC:1:hello", "plain"]);
    }
}

#[cfg(test)]
mod scale_tests {
    use super::*;

    const DEK: [u8; 32] = [9; 32];

    fn add_text(storage: &Storage, text: &str, dek: Option<&[u8; 32]>) -> String {
        let flavors = ClipboardFlavors {
            text_plain: Some(text.to_string()),
            ..Default::default()
        };
        let hash = hash_bytes(format!("{text}-{}-{}", text.len(), rand_suffix()).as_bytes());
        storage
            .create_entry(ContentType::Text, &flavors, None, None, None, &hash, dek)
            .unwrap()
            .0
            .id
    }

    fn rand_suffix() -> String {
        ulid::Ulid::generate().to_string()
    }

    #[test]
    fn encrypted_search_is_case_insensitive_and_paginates() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        add_text(&storage, "Grüezi aus Zürich am See", Some(&DEK));
        add_text(&storage, "Meeting notes about the ferry", Some(&DEK));
        add_text(&storage, "Another note about the ferry", Some(&DEK));
        add_text(&storage, "Der Zug nach Murten fährt um 7:42", Some(&DEK));

        let (page, total) = storage
            .list_entries(50, 0, None, None, None, false, Some("GRÜEZI"), Some(&DEK))
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(
            page[0].text_content.as_deref(),
            Some("Grüezi aus Zürich am See")
        );

        let (page, total) = storage
            .list_entries(50, 0, None, None, None, false, Some("ZÜRICH"), Some(&DEK))
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(
            page[0].text_content.as_deref(),
            Some("Grüezi aus Zürich am See")
        );

        let (first, total) = storage
            .list_entries(1, 0, None, None, None, false, Some("ferry"), Some(&DEK))
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(first.len(), 1);
        let (second, total) = storage
            .list_entries(1, 1, None, None, None, false, Some("ferry"), Some(&DEK))
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(second.len(), 1);
        assert_ne!(first[0].id, second[0].id);
        let (beyond, total) = storage
            .list_entries(1, 2, None, None, None, false, Some("ferry"), Some(&DEK))
            .unwrap();
        assert_eq!(total, 2);
        assert!(beyond.is_empty());
    }

    #[test]
    fn unfiltered_list_and_count_follow_inserts_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        assert_eq!(storage.count_entries().unwrap(), 0);
        assert_eq!(
            storage
                .list_entries(50, 0, None, None, None, false, None, None)
                .unwrap()
                .1,
            0
        );

        let ids = [
            add_text(&storage, "one", None),
            add_text(&storage, "two", None),
            add_text(&storage, "three", None),
        ];
        assert_eq!(storage.count_entries().unwrap(), 3);
        assert_eq!(
            storage
                .list_entries(50, 0, None, None, None, false, None, None)
                .unwrap()
                .1,
            3
        );

        assert!(storage.delete_entry(&ids[0]).unwrap());
        assert!(!storage.delete_entry("01ARZ3NDEKTSV4RRFFQ69G5FAV").unwrap());
        assert_eq!(storage.count_entries().unwrap(), 2);
        let (entries, total) = storage
            .list_entries(50, 0, None, None, None, false, None, None)
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(entries.len(), 2);
    }
    #[test]
    fn a_search_page_marks_a_damaged_entry_unreadable_and_returns_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path()).unwrap();
        let good_id = add_text(&storage, "needle in the good entry", Some(&DEK));
        let bad_id = add_text(&storage, "needle in the damaged entry", Some(&DEK));
        let bad_ciphertext = format!(
            "ENC:1:{}",
            copywraith_core::content::bytes_to_base64(&[0u8; 64])
        );
        Connection::open(dir.path().join("copywraith.db"))
            .unwrap()
            .execute(
                "UPDATE entries SET text_html = ?1 WHERE id = ?2",
                params![bad_ciphertext, bad_id],
            )
            .unwrap();

        let (page, total) = storage
            .list_entries_checked(50, 0, None, None, None, false, Some("needle"), Some(&DEK))
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(page.len(), 2);
        let bad = page
            .iter()
            .find(|listed| listed.entry.id == bad_id)
            .unwrap();
        assert!(bad.unreadable);
        assert_eq!(bad.entry.text_content, None);
        assert!(bad.entry.sensitive);
        let good = page
            .iter()
            .find(|listed| listed.entry.id == good_id)
            .unwrap();
        assert!(!good.unreadable);
        assert_eq!(
            good.entry.text_content.as_deref(),
            Some("needle in the good entry")
        );
    }
}
