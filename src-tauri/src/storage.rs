use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::Mutex;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};

use std::time::{Duration, Instant};

use chrono::Utc;
use copywraith_core::models::{ClipboardEntry, ClipboardFlavors, ContentType};
use rusqlite::{params, Connection, OptionalExtension};

use serde::{Deserialize, Serialize};

use sha2::{Digest, Sha256};
use ulid::Ulid;

use crate::models::{
    HistoryImportResult, RetentionLimits, RetentionSummary, Settings, StorageUsage,
};

#[cfg(test)]
#[allow(dead_code)]
#[path = "storage/replication.rs"]
mod replication;

#[cfg(test)]
#[allow(dead_code)]
#[path = "storage/ingress.rs"]
pub(crate) mod ingress;

#[cfg(test)]
#[derive(Clone, Copy)]
enum CaptureAuthority<'a> {
    Current,
    Registration(&'a str),
}

#[cfg(test)]
fn record_capture_in(
    db: &Connection,
    id: &str,
    hash: &str,
    authority: CaptureAuthority<'_>,
) -> anyhow::Result<()> {
    match authority {
        CaptureAuthority::Current => replication::record_capture(db, id, hash),
        CaptureAuthority::Registration(registration) => {
            ingress::associate_capture(db, id, hash, registration)
        }
    }
}

const ENTRY_SELECT_COLUMNS: &str =
    "id, content_type, text_content, text_plain, text_html, text_rtf, blob_hash, blob_size, source_app, starred, sensitive, created_at, updated_at, sensitive_override";

/// Prefix of in-progress blob writes waiting for an atomic rename.
const BLOB_TEMP_PREFIX: &str = ".tmp-";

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
    // The entry comes from row_to_entry: detection and the answer given on this
    // device are already in it.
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

/// Text payload bytes held by one row, counting stored flavor columns or the
/// legacy `text_content` when no flavor column is set. Using `octet_length`
/// avoids reading the text just to measure it.
const TEXT_BYTES_SQL: &str = "CASE WHEN text_plain IS NOT NULL OR text_html IS NOT NULL OR text_rtf IS NOT NULL THEN COALESCE(octet_length(text_plain), 0) + COALESCE(octet_length(text_html), 0) + COALESCE(octet_length(text_rtf), 0) ELSE COALESCE(octet_length(text_content), 0) END";

/// Minimum spacing between automatic retention sweeps triggered by new clips.
const RETENTION_CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);

struct RetentionCandidate {
    id: String,
    blob_hash: Option<String>,
}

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

/// How old a leftover temporary blob must be before a new storage open deletes
/// it. Another process may still be writing its own temporary file, so fresh
/// files are left alone.
const STALE_BLOB_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Write `data` through a unique temporary file in the destination directory,
/// flush it, and rename it into place.
///
/// Kept as a standalone helper to match the server's `write_file_atomic` name
/// and step order for a later shared implementation.
fn write_file_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp_path = parent.join(format!("{}{}", BLOB_TEMP_PREFIX, Ulid::generate()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }

    // std::fs::rename replaces an existing destination on every supported
    // platform, so a corrupt file at the final path is replaced atomically.
    if let Err(error) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }

    // Best effort: make the new directory entry durable too. Some filesystems
    // refuse fsync on a directory; the file itself is already flushed above.
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Remove temporary blob files left behind by a crashed process. Only stale
/// files are removed so a second process's in-flight write is never touched.
fn remove_stale_blob_temp_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !name.starts_with(BLOB_TEMP_PREFIX) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if now
            .duration_since(modified)
            .is_ok_and(|age| age > STALE_BLOB_TEMP_AGE)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub struct LocalStorage {
    db: Mutex<Connection>,
    blob_dir: std::path::PathBuf,
    paste_files_dir: std::path::PathBuf,
    db_path: std::path::PathBuf,
    last_retention_check: Mutex<Option<Instant>>,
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

/// Result of a history search, including whether the rows came from the
/// one-edit typo fallback rather than an exact substring match.
#[derive(Debug, Clone)]
pub struct EntrySearchResult {
    pub entries: Vec<ClipboardEntry>,
    pub approximate_search: bool,
}

/// Progress through a descending walk of the server's history.
///
/// A walk can take several requests and is cancelled when the app exits or a
/// manual sync stops waiting. Saving the newest key of the walk (`top`) next to
/// the boundary of the last finished page (`before`) lets the next attempt
/// continue where this one stopped instead of starting over. `top` becomes the
/// pull watermark once the walk reaches the watermark or the end of history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPull {
    pub top_updated_at: String,
    pub top_id: String,
    pub before_updated_at: String,
    pub before_id: String,
}

/// A clip whose remote content the server answered for but could not deliver
/// usefully (a blob that keeps failing, a hash mismatch, and so on).
///
/// The pull walk treats such an entry as handled and moves on; this record
/// retries the clip itself later without re-walking the pages around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedSyncEntry {
    pub entry_id: String,
    pub attempts: u32,
    pub next_attempt_at: String,
    pub first_failed_at: String,
    pub entry_json: String,
    pub last_error: String,
}

/// How many remembered failed clips are kept; the oldest are dropped first.
pub const MAX_FAILED_SYNC_ENTRIES: usize = 500;

/// Combine automatic detection with the person's device-local answer.
///
/// `None` keeps the historical conservative behavior: either the stored or the
/// freshly detected classification can mark an entry. An explicit answer is
/// authoritative in both directions, so clearing a false positive is not undone
/// the next time the row is read.
fn effective_sensitive(stored: bool, user_override: Option<bool>, detected: bool) -> bool {
    user_override.unwrap_or(stored || detected)
}

fn parse_sensitive_override(value: Option<i32>) -> rusqlite::Result<Option<bool>> {
    match value {
        None => Ok(None),
        Some(0) => Ok(Some(false)),
        Some(1) => Ok(Some(true)),
        Some(value) => Err(rusqlite::Error::IntegralValueOutOfRange(13, value.into())),
    }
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
    let stored_sensitive = row.get::<_, i32>(10)? != 0;
    let user_override = parse_sensitive_override(row.get(13)?)?;
    let sensitive = effective_sensitive(
        stored_sensitive,
        user_override,
        flavors.contains_sensitive_data(),
    );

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

/// Shortest query that gets a one-edit typo fallback. Shorter terms would
/// match too much of the history to be useful.
const FUZZY_SEARCH_MIN_CHARS: usize = 6;

/// Cap the number of generated LIKE branches for a pasted paragraph.
const FUZZY_SEARCH_MAX_CHARS: usize = 40;

fn escaped_like_literal(chars: &[char]) -> String {
    chars
        .iter()
        .map(|character| escape_like_pattern(&character.to_string()))
        .collect()
}

/// Cheap literal conditions that must hold before the full edit patterns run.
/// With one edit, one half of the query is always intact; a transposition
/// across the middle breaks both halves, so include the middle-swapped order.
fn fuzzy_prefilter_patterns(query: &str) -> Vec<String> {
    let chars: Vec<char> = query.chars().collect();
    if chars.len() < FUZZY_SEARCH_MIN_CHARS || chars.len() > FUZZY_SEARCH_MAX_CHARS {
        return Vec::new();
    }

    let split = chars.len() / 2;
    let mut patterns = std::collections::BTreeSet::new();
    patterns.insert(escaped_like_literal(&chars[..split]));
    patterns.insert(escaped_like_literal(&chars[split..]));
    if split > 0 && split < chars.len() && chars[split - 1] != chars[split] {
        let mut swapped = chars.clone();
        swapped.swap(split - 1, split);
        patterns.insert(escaped_like_literal(&swapped));
    }
    patterns.into_iter().collect()
}

/// Build LIKE patterns for the query with one edit (an extra character, a
/// wrong character, a missing character or two adjacent characters swapped).
/// Wildcards are escaped except for the single `_` introduced by an edit.
fn fuzzy_like_patterns(query: &str) -> Vec<String> {
    let chars: Vec<char> = query.chars().collect();
    if chars.len() < FUZZY_SEARCH_MIN_CHARS || chars.len() > FUZZY_SEARCH_MAX_CHARS {
        return Vec::new();
    }

    let escape = |character: char| escape_like_pattern(&character.to_string());
    let mut patterns = std::collections::BTreeSet::new();

    // Extra character in the query: drop one.
    for skipped in 0..chars.len() {
        let mut pattern = String::new();
        for (index, character) in chars.iter().enumerate() {
            if index != skipped {
                pattern.push_str(&escape(*character));
            }
        }
        patterns.insert(pattern);
    }

    // Wrong character in the query: allow any one character in that spot.
    for wrong in 0..chars.len() {
        let mut pattern = String::new();
        for (index, character) in chars.iter().enumerate() {
            if index == wrong {
                pattern.push('_');
            } else {
                pattern.push_str(&escape(*character));
            }
        }
        patterns.insert(pattern);
    }

    // Missing character in the query: allow one anywhere, including the ends.
    for missing in 0..=chars.len() {
        let mut pattern = String::new();
        for (index, character) in chars.iter().enumerate() {
            if index == missing {
                pattern.push('_');
            }
            pattern.push_str(&escape(*character));
        }
        if missing == chars.len() {
            pattern.push('_');
        }
        patterns.insert(pattern);
    }

    // Adjacent transposition.
    for swapped in 0..chars.len().saturating_sub(1) {
        if chars[swapped] == chars[swapped + 1] {
            continue;
        }
        let mut pattern = String::new();
        for (index, character) in chars.iter().enumerate() {
            let chosen = if index == swapped {
                chars[swapped + 1]
            } else if index == swapped + 1 {
                chars[swapped]
            } else {
                *character
            };
            pattern.push_str(&escape(chosen));
        }
        patterns.insert(pattern);
    }

    patterns.into_iter().collect()
}

fn query_entries(
    db: &Connection,
    limit: u32,
    offset: u32,
    conditions: &[String],
    mut param_values: Vec<Box<dyn rusqlite::types::ToSql>>,
) -> anyhow::Result<Vec<ClipboardEntry>> {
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

/// Add `star_changed`: set while a star set or removed here has not reached the
/// server. In a database without it, a queued row with a star has one to send.
/// A queued row without a star looks the same whether the star was removed or
/// never set, so it sends none: a removed star that comes back can be seen and
/// removed again, but one lost on every device goes unnoticed.
fn ensure_star_changed_column(conn: &Connection) -> anyhow::Result<()> {
    if has_entries_column(conn, "star_changed") {
        return Ok(());
    }

    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(
        "ALTER TABLE entries ADD COLUMN star_changed INTEGER DEFAULT 0;
         UPDATE entries SET star_changed = 1 WHERE synced = 0 AND starred = 1;",
    )?;
    tx.commit()?;
    Ok(())
}

/// Change only verified v1 rich hashes. Row IDs and pending changes stay
/// attached to the original entries, including those in the graveyard.
fn upgrade_rich_hashes(db: &Connection) -> anyhow::Result<()> {
    let tx = db.unchecked_transaction()?;
    if tx.execute(
        "INSERT OR IGNORE INTO settings(key,value) VALUES ('typed_payloads_v1','1')",
        [],
    )? != 0
    {
        let mut query = tx.prepare(&format!(
            "SELECT {ENTRY_SELECT_COLUMNS}, content_hash FROM entries
             WHERE blob_hash IS NULL AND content_type IN ('html','rtf','file') ORDER BY id"
        ))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let entry = row_to_entry(row)?;
            let old: String = row.get(14)?;
            if entry
                .flavors
                .legacy_rich_hash(entry.content_type, None)
                .as_ref()
                == Some(&old)
            {
                let hash = entry.flavors.payload_hash(entry.content_type, None);
                tx.execute(
                    "UPDATE entries SET content_hash = ?1 WHERE id = ?2",
                    params![hash, entry.id],
                )?;
            }
        }
    }
    tx.commit()?;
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

/// How long a copy made for pasting to another program is kept.
const PASTE_FILE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Remove paste copies whose blob no longer exists or that are more than a day
/// old. Runs at startup, outside the database lock.
fn cleanup_paste_files(paste_files_dir: &Path, blob_dir: &Path, now: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(paste_files_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.file_type().is_dir() {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let hash = entry.file_name();
        let hash = hash.to_string_lossy();
        if !copywraith_core::content::is_valid_hash(&hash)
            || !blob_dir.join(hash.as_ref()).is_file()
        {
            let _ = std::fs::remove_dir_all(&path);
            continue;
        }
        let Ok(files) = std::fs::read_dir(&path) else {
            continue;
        };
        let mut remaining = 0usize;
        for file in files.flatten() {
            let file_path = file.path();
            let Ok(file_meta) = std::fs::symlink_metadata(&file_path) else {
                continue;
            };
            let stale = match file_meta.modified() {
                Ok(modified) => now
                    .duration_since(modified)
                    .is_ok_and(|age| age > PASTE_FILE_MAX_AGE),
                Err(_) => true,
            };
            if !file_meta.file_type().is_file() || stale {
                if file_meta.file_type().is_dir() {
                    let _ = std::fs::remove_dir_all(&file_path);
                } else {
                    let _ = std::fs::remove_file(&file_path);
                }
            } else {
                remaining += 1;
            }
        }
        if remaining == 0 {
            let _ = std::fs::remove_dir(&path);
        }
    }
}

impl LocalStorage {
    pub fn new(data_dir: &Path) -> anyhow::Result<Self> {
        let db_path = data_dir.join("copywraith.db");
        let blob_dir = data_dir.join("blobs");
        let paste_files_dir = data_dir.join("paste-files");
        std::fs::create_dir_all(&blob_dir)?;
        std::fs::create_dir_all(&paste_files_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&blob_dir, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&paste_files_dir, std::fs::Permissions::from_mode(0o700))?;
        }
        remove_stale_blob_temp_files(&blob_dir);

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
                sensitive_override INTEGER CHECK (sensitive_override IN (0, 1)),
                synced INTEGER DEFAULT 0,
                star_changed INTEGER DEFAULT 0,
                local_only INTEGER DEFAULT 0,
                push_error TEXT,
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

            CREATE TABLE IF NOT EXISTS sync_failed_entries (
                entry_id TEXT PRIMARY KEY,
                attempts INTEGER NOT NULL,
                next_attempt_at TEXT NOT NULL,
                first_failed_at TEXT NOT NULL,
                entry_json TEXT NOT NULL,
                last_error TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_sync_failed_next ON sync_failed_entries(next_attempt_at);
            ",
        )?;

        // Migration: add sensitive column if missing (existing databases)
        ensure_entries_column(&conn, "sensitive", "INTEGER DEFAULT 0")?;
        // Device-local answer to sensitivity detection: NULL means automatic,
        // 0 means explicitly not sensitive, and 1 means explicitly sensitive.
        ensure_entries_column(
            &conn,
            "sensitive_override",
            "INTEGER CHECK (sensitive_override IN (0, 1))",
        )?;

        ensure_entries_column(&conn, "text_plain", "TEXT")?;
        ensure_entries_column(&conn, "text_html", "TEXT")?;
        ensure_entries_column(&conn, "text_rtf", "TEXT")?;
        ensure_entries_column(&conn, "search_text", "TEXT")?;
        ensure_star_changed_column(&conn)?;
        ensure_entries_column(&conn, "local_only", "INTEGER DEFAULT 0")?;
        ensure_entries_column(&conn, "push_error", "TEXT")?;
        // Created only after the column migration above so a database written
        // by an older version opens before the index exists. An older app
        // version does not know about `deleted_at` and will show these rows
        // again until it is updated.
        ensure_entries_column(&conn, "deleted_at", "TEXT")?;
        ensure_entries_column(&conn, "restored_at", "INTEGER")?;

        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_entries_deleted_at
             ON entries(deleted_at) WHERE deleted_at IS NOT NULL;",
        )?;

        backfill_flavor_columns(&conn)?;
        upgrade_rich_hashes(&conn)?;
        #[cfg(test)]
        let conn = {
            let mut conn = conn;
            replication::initialize(&mut conn)?;
            ingress::initialize(&mut conn)?;
            conn
        };
        cleanup_paste_files(&paste_files_dir, &blob_dir, std::time::SystemTime::now());

        let storage = Self {
            db: Mutex::new(conn),
            blob_dir,
            db_path,
            paste_files_dir,
            last_retention_check: Mutex::new(None),
        };
        if let Err(error) = storage.purge_expired_graveyard_at(Utc::now()) {
            log::warn!("Failed to purge expired graveyard entries: {}", error);
        }
        if let Err(error) = storage.apply_configured_retention_at(Utc::now()) {
            log::warn!(
                "Failed to apply local retention limits at startup: {}",
                error
            );
        }
        if let Ok(mut last) = storage.last_retention_check.lock() {
            *last = Some(Instant::now());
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
        self.insert_entry_with_local_only(
            content_type,
            flavors,
            blob_data,
            content_hash,
            source_app,
            false,
        )
    }

    /// Insert a capture, recording whether the source allowed cloud upload.
    /// Local-only entries are stored as already synced so neither the periodic
    /// loop nor a direct capture push sends them to a server.
    pub fn insert_entry_with_local_only(
        &self,
        content_type: ContentType,
        flavors: &ClipboardFlavors,
        blob_data: Option<&[u8]>,
        content_hash: &str,
        source_app: Option<&str>,
        local_only: bool,
    ) -> anyhow::Result<Option<ClipboardEntry>> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let result = self.insert_entry_in(
            &tx,
            content_type,
            flavors,
            blob_data,
            content_hash,
            source_app,
            local_only,
            #[cfg(test)]
            CaptureAuthority::Current,
        )?;
        tx.commit()?;
        drop(db);
        self.maybe_apply_configured_retention();
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_entry_in(
        &self,
        db: &rusqlite::Transaction<'_>,
        content_type: ContentType,
        flavors: &ClipboardFlavors,
        blob_data: Option<&[u8]>,
        content_hash: &str,
        source_app: Option<&str>,
        local_only: bool,
        #[cfg(test)] authority: CaptureAuthority<'_>,
    ) -> anyhow::Result<Option<ClipboardEntry>> {
        let resolved_flavors = flavors.clone().merge_legacy(content_type, None);
        let legacy_text_content = resolved_flavors.to_legacy_text_content(content_type);
        let search_text = resolved_flavors.best_plain_text();

        // Check for duplicate
        let existing: Option<(String, i32)> = db
            .query_row(
                "SELECT id, local_only FROM entries WHERE content_hash = ?1",
                params![content_hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        if let Some((id, existing_local_only)) = existing {
            self.write_blob(blob_data)?;
            let now = Utc::now();
            // Recopying a deleted clip revives it at the top instead of being
            // blocked by the content-hash uniqueness constraint.
            if local_only {
                db.execute(
                    "UPDATE entries SET updated_at = ?1, deleted_at = NULL, push_error = NULL, local_only = 1, synced = 1 WHERE id = ?2",
                    params![now.to_rfc3339(), id],
                )?;
            } else if existing_local_only != 0 {
                // The same content was copied later from an app that allows
                // upload; queue it again.
                db.execute(
                    "UPDATE entries SET updated_at = ?1, deleted_at = NULL, push_error = NULL, local_only = 0, synced = 0 WHERE id = ?2",
                    params![now.to_rfc3339(), id],
                )?;
            } else {
                db.execute(
                    "UPDATE entries SET updated_at = ?1, deleted_at = NULL, push_error = NULL WHERE id = ?2",
                    params![now.to_rfc3339(), id],
                )?;
            }
            #[cfg(test)]
            if !local_only {
                let recovered = replication::recover_blocked_capture(db, &id)?
                    || match authority {
                        CaptureAuthority::Current => false,
                        CaptureAuthority::Registration(registration) => {
                            ingress::renew_unprepared_capture(db, &id, content_hash, registration)?
                        }
                    };
                if recovered {
                    record_capture_in(db, &id, content_hash, authority)?;
                }
            }
            return Ok(None); // Duplicate, moved to top
        }

        let (blob_hash, blob_size) = self.write_blob(blob_data)?;

        let now = Utc::now();
        let id = Ulid::generate().to_string();

        let sensitive =
            effective_sensitive(false, None, resolved_flavors.contains_sensitive_data());
        let synced = if local_only { 1 } else { 0 };

        db.execute(
            "INSERT INTO entries (id, content_type, text_content, text_plain, text_html, text_rtf, search_text, blob_hash, blob_size, content_hash, source_app, starred, sensitive, synced, local_only, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?13, ?14, ?15, ?16)",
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
                synced,
                local_only as i32,
                now.to_rfc3339(),
                now.to_rfc3339(),
            ],
        )?;

        // params! borrows the payload, so the return needs no second clone.
        let entry = ClipboardEntry {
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
        };
        #[cfg(test)]
        if !local_only {
            record_capture_in(db, &entry.id, content_hash, authority)?;
        }
        Ok(Some(entry))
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
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let inserted = self.insert_remote_entry_in(
            &tx,
            remote,
            content_type,
            flavors,
            blob_data,
            content_hash,
            source_app,
            starred,
        )?;
        tx.commit()?;
        Ok(inserted)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_remote_entry_in(
        &self,
        tx: &Connection,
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
        let sensitive =
            effective_sensitive(false, None, resolved_flavors.contains_sensitive_data());

        let existing: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT content_hash, blob_hash FROM entries WHERE content_hash = ?1 OR id = ?2 ORDER BY content_hash = ?1 DESC LIMIT 1",
                params![content_hash, remote.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        if let Some((known_hash, known_blob)) = existing {
            if let Some(bytes) = blob_data {
                if known_hash == content_hash
                    && known_blob == Some(copywraith_core::content::hash_bytes(bytes))
                {
                    self.write_blob(Some(bytes))?;
                }
            }
            // Already present locally, either by payload or because this exact
            // server row was pulled before. The caller applies remote starred
            // state separately so unpushed local changes are not clobbered.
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

        Ok(true)
    }

    /// Write blob bytes into the content-addressed blob directory.
    ///
    /// Returns the `(hash, size)` pair to store on the entry row, or
    /// `(None, None)` when there is no blob.
    ///
    /// A blob already at the final path is trusted only after its length and
    /// SHA-256 hash are checked; a truncated file left by an interrupted write
    /// (or any corrupt file) is replaced. New bytes go to a unique temporary
    /// file, are flushed with `sync_all`, and are renamed into place so a crash
    /// can never leave a partial file under the final name.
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
        if self.blob_matches(&blob_path, &hash, data.len()) {
            return Ok((Some(hash), Some(data.len() as u64)));
        }

        write_file_atomic(&blob_path, data)?;

        Ok((Some(hash), Some(data.len() as u64)))
    }

    /// Whether the file at `path` is a complete, uncorrupted copy of `hash`.
    fn blob_matches(&self, path: &Path, hash: &str, expected_len: usize) -> bool {
        let Ok(metadata) = std::fs::metadata(path) else {
            return false;
        };
        if !metadata.is_file() || metadata.len() != expected_len as u64 {
            return false;
        }
        std::fs::read(path)
            .map(|bytes| copywraith_core::content::hash_bytes(&bytes) == hash)
            .unwrap_or(false)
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

    /// Record the person's sensitivity decision for one entry on this device.
    ///
    /// This deliberately does not touch `synced` or `updated_at`: the decision
    /// is device-local presentation metadata, not part of the synchronized
    /// entry. Returns false when no entry has the id.
    pub fn set_sensitive_override(&self, id: &str, sensitive: bool) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let rows = db.execute(
            "UPDATE entries SET sensitive_override = ?1 WHERE id = ?2",
            params![sensitive as i32, id],
        )?;
        Ok(rows > 0)
    }

    pub fn get_entries(
        &self,
        limit: u32,
        offset: u32,
        starred_only: bool,
        search: Option<&str>,
    ) -> anyhow::Result<Vec<ClipboardEntry>> {
        Ok(self
            .get_entries_with_search(limit, offset, starred_only, search)?
            .entries)
    }

    pub fn get_entries_with_search(
        &self,
        limit: u32,
        offset: u32,
        starred_only: bool,
        search: Option<&str>,
    ) -> anyhow::Result<EntrySearchResult> {
        let db = self.db.lock().unwrap();

        let mut base_conditions = vec!["deleted_at IS NULL".to_string()];
        if starred_only {
            base_conditions.push("starred = 1".to_string());
        }

        let Some(query) = search.filter(|q| !q.is_empty()) else {
            let entries = query_entries(&db, limit, offset, &base_conditions, Vec::new())?;
            return Ok(EntrySearchResult {
                entries,
                approximate_search: false,
            });
        };

        let exact_params = || {
            vec![Box::new(format!("%{}%", escape_like_pattern(query)))
                as Box<dyn rusqlite::types::ToSql>]
        };
        // Base conditions are literals, so the exact LIKE is parameter 1.
        let mut exact_conditions = base_conditions.clone();
        exact_conditions.push("search_text LIKE ?1 ESCAPE '\\'".to_string());

        let entries = query_entries(&db, limit, offset, &exact_conditions, exact_params())?;
        if !entries.is_empty() {
            return Ok(EntrySearchResult {
                entries,
                approximate_search: false,
            });
        }

        // An offset past the end of exact matches must stay empty instead of
        // turning into fuzzy results on a later page.
        if offset > 0 {
            let exact_first = query_entries(&db, 1, 0, &exact_conditions, exact_params())?;
            if !exact_first.is_empty() {
                return Ok(EntrySearchResult {
                    entries,
                    approximate_search: false,
                });
            }
        }

        let patterns = fuzzy_like_patterns(query);
        let prefilter_patterns = fuzzy_prefilter_patterns(query);
        if patterns.is_empty() || prefilter_patterns.is_empty() {
            return Ok(EntrySearchResult {
                entries,
                approximate_search: false,
            });
        }

        let mut fuzzy_conditions = base_conditions;
        let mut fuzzy_params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        let mut prefilter_branches = Vec::with_capacity(prefilter_patterns.len());
        for pattern in prefilter_patterns {
            let index = fuzzy_params.len() + 1;
            prefilter_branches.push(format!("search_text LIKE ?{} ESCAPE '\\'", index));
            fuzzy_params.push(Box::new(format!("%{}%", pattern)));
        }
        fuzzy_conditions.push(format!("({})", prefilter_branches.join(" OR ")));

        let mut branches = Vec::with_capacity(patterns.len());
        for pattern in patterns {
            let index = fuzzy_params.len() + 1;
            branches.push(format!("search_text LIKE ?{} ESCAPE '\\'", index));
            fuzzy_params.push(Box::new(format!("%{}%", pattern)));
        }
        fuzzy_conditions.push(format!("({})", branches.join(" OR ")));

        let entries = query_entries(&db, limit, offset, &fuzzy_conditions, fuzzy_params)?;
        Ok(EntrySearchResult {
            entries,
            approximate_search: true,
        })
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
        #[cfg(test)]
        let revision = ", sync_revision = sync_revision + 1";
        #[cfg(not(test))]
        let revision = "";
        db.execute(
            &format!("UPDATE entries SET starred = ?1, star_changed = 1, synced = 0, push_error = NULL, updated_at = ?2{revision} WHERE id = ?3"),
            params![new_value, now.to_rfc3339(), id],
        )?;
        Ok(new_value == 1)
    }

    pub fn can_push(&self, entry: &ClipboardEntry) -> anyhow::Result<bool> {
        let db = self.db.lock().unwrap();
        let revision: Option<String> = db
            .query_row(
                "SELECT updated_at FROM entries WHERE id = ?1 AND synced = 0 AND local_only = 0
             AND push_error IS NULL AND deleted_at IS NULL",
                [&entry.id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(revision.is_some_and(|value| {
            chrono::DateTime::parse_from_rfc3339(&value).is_ok_and(|v| v == entry.updated_at)
        }))
    }

    /// The star to send along with an entry: `None` unless it was set or removed
    /// here since the last push. The server keeps its own star then, which
    /// another device may have set.
    pub fn star_to_push(&self, id: &str) -> anyhow::Result<Option<bool>> {
        let db = self.db.lock().unwrap();
        let starred = db
            .query_row(
                "SELECT starred FROM entries WHERE id = ?1 AND star_changed = 1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(starred)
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
                "SELECT starred, star_changed, deleted_at, id FROM entries WHERE content_hash = ?1",
                params![content_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        let Some((current_starred, star_changed, deleted_at, id)) = row else {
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
                 SET deleted_at = NULL, updated_at = ?1, starred = ?2, synced = 1, star_changed = 0, push_error = NULL
                 WHERE id = ?3 AND deleted_at IS NOT NULL",
                params![remote_updated_at.to_rfc3339(), remote_starred as i32, id],
            )?;
            tx.commit()?;
            return Ok(RemoteReconcile::Revived);
        }

        // A fresh copy has no star intent. Its pull can beat the push reply,
        // so reconcile before advancing the cursor without changing its revision.
        let target = if remote_starred { 1 } else { 0 };
        if star_changed != 0 || current_starred == target {
            return Ok(RemoteReconcile::Existing);
        }
        let now = Utc::now();
        db.execute(
            "UPDATE entries SET starred = ?1, updated_at = CASE WHEN synced = 1 THEN ?2 ELSE updated_at END
             WHERE content_hash = ?3 AND star_changed = 0 AND deleted_at IS NULL",
            params![target, now.to_rfc3339(), content_hash],
        )?;
        Ok(RemoteReconcile::Existing)
    }

    /// Protocol harness only. Local graveyard and retention actions stay local.
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn delete_everywhere(&self, id: &str) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        if !tx.query_row("SELECT EXISTS(SELECT 1 FROM entries WHERE id = ?1 AND local_only = 0 AND deleted_at IS NULL)",[id],|row| row.get::<_,bool>(0))? {
            return Ok(false);
        }
        replication::queue_deletion(&tx, id)?;

        // Capture the file reference before committing the deletion and its outbox.
        let blob_hash: Option<String> = tx
            .query_row(
                "SELECT blob_hash FROM entries WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();

        let rows = tx.execute("DELETE FROM entries WHERE id = ?1", params![id])?;
        tx.commit()?;
        if let Some(hash) = blob_hash {
            self.remove_blob_if_unreferenced(&db, &hash);
        }
        Ok(rows > 0)
    }

    /// Move an entry to the local graveyard. It stays restorable for 24 hours
    /// and its blob is kept until the row is purged.
    pub fn delete_entry(&self, id: &str) -> anyhow::Result<bool> {
        self.delete_entry_at(id, Utc::now())
    }

    /// Compute exactly which unstarred rows the retention limits would remove.
    fn plan_retention(
        &self,
        db: &Connection,
        now: chrono::DateTime<Utc>,
        limits: &RetentionLimits,
        compute_bytes: bool,
        server_configured_override: Option<bool>,
    ) -> anyhow::Result<(Vec<RetentionCandidate>, RetentionSummary)> {
        // On a database that also has the graveyard column (#293), graveyard
        // rows are not active history: they are neither counted nor removed by
        // retention limits, and their own 24 h purge handles them.
        let active_filter = if has_entries_column(db, "deleted_at") {
            " AND deleted_at IS NULL"
        } else {
            ""
        };
        let kept_starred_sql = format!(
            "SELECT COUNT(*) FROM entries WHERE starred = 1{}",
            active_filter
        );
        let kept_starred: i64 = db.query_row(&kept_starred_sql, [], |row| row.get(0))?;
        let mut summary = RetentionSummary {
            kept_starred_entries: kept_starred as u32,
            ..Default::default()
        };

        let server_configured = match server_configured_override {
            Some(value) => value,
            None => {
                db.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM settings
                         WHERE key IN ('server_url_primary', 'server_url_fallback', 'server_url')
                           AND TRIM(value) <> ''
                     )",
                    [],
                    |row| row.get::<_, i64>(0),
                )? != 0
            }
        };

        let cutoff = (limits.max_age_days > 0)
            .then(|| now - chrono::Duration::days(limits.max_age_days as i64));
        let bytes_expr = if compute_bytes {
            format!("COALESCE(blob_size, 0) + {}", TEXT_BYTES_SQL)
        } else {
            "0".to_string()
        };
        let sql = format!(
            "SELECT id, updated_at, blob_hash, synced, {}, restored_at
             FROM entries WHERE starred = 0{}
             ORDER BY updated_at DESC, id DESC",
            bytes_expr, active_filter
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i32>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<i64>>(5)?,
            ))
        })?;

        let mut revisions = Sha256::new();
        revisions.update(serde_json::to_vec(&(limits, server_configured))?);
        let mut removed = Vec::new();
        let mut removed_bytes = 0u64;
        let mut kept_entries = 0u32;
        let mut kept_bytes = 0u64;
        // Bytes that count against the size budget; an oversized newest clip is
        // kept without eating the budget for the smaller clips behind it.
        let mut budget_bytes = 0u64;
        let mut kept_unsynced = 0u32;
        let mut newest_pending = true;

        for row in rows {
            let (id, updated_text, blob_hash, synced, raw_bytes, restored_at) = row?;
            // Preserve original dates and give restored history a day before any sweep.
            if restored_at.is_some_and(|at| at > (now - chrono::Duration::days(1)).timestamp()) {
                kept_entries += 1;
                kept_bytes = kept_bytes.saturating_add(raw_bytes.max(0) as u64);
                continue;
            }
            if server_configured && synced == 0 {
                // A clip that has not reached the server may exist only here.
                kept_unsynced += 1;
                continue;
            }
            let is_newest = newest_pending;
            newest_pending = false;

            let bytes = raw_bytes.max(0) as u64;
            let updated_at = chrono::DateTime::parse_from_rfc3339(&updated_text)
                .ok()
                .map(|value| value.with_timezone(&Utc));
            let too_old = cutoff
                .is_some_and(|cutoff| updated_at.is_some_and(|updated_at| updated_at < cutoff));
            let exceeds_count = limits.max_entries > 0 && kept_entries >= limits.max_entries;
            let oversized = limits.max_bytes > 0 && bytes > limits.max_bytes;
            let exceeds_bytes = !is_newest
                && limits.max_bytes > 0
                && (oversized || budget_bytes.saturating_add(bytes) > limits.max_bytes);

            if too_old || (!is_newest && (exceeds_count || exceeds_bytes)) {
                removed_bytes = removed_bytes.saturating_add(bytes);
                revisions.update(serde_json::to_vec(&(&id, &updated_text))?);
                removed.push(RetentionCandidate { id, blob_hash });
                continue;
            }

            kept_entries += 1;
            kept_bytes = kept_bytes.saturating_add(bytes);
            if limits.max_bytes > 0 && bytes <= limits.max_bytes {
                budget_bytes = budget_bytes.saturating_add(bytes);
            }
        }

        summary.preview_id = hex_digest(&revisions.finalize());
        summary.removed_entries = removed.len() as u32;
        summary.removed_bytes = removed_bytes;
        summary.kept_unstarred_entries = kept_entries;
        summary.kept_unstarred_bytes = kept_bytes;
        summary.kept_unsynced_entries = kept_unsynced;
        Ok((removed, summary))
    }

    /// What cleanup would do right now with the given limits, without deleting.
    pub fn preview_retention_at(
        &self,
        now: chrono::DateTime<Utc>,
        limits: &RetentionLimits,
    ) -> anyhow::Result<RetentionSummary> {
        self.preview_retention_with_server_state_at(now, limits, None)
    }

    pub fn preview_retention_with_server_state_at(
        &self,
        now: chrono::DateTime<Utc>,
        limits: &RetentionLimits,
        server_configured: Option<bool>,
    ) -> anyhow::Result<RetentionSummary> {
        let db = self.db.lock().unwrap();
        let (_, summary) = self.plan_retention(&db, now, limits, true, server_configured)?;
        Ok(summary)
    }

    /// Remove the unstarred rows chosen by `plan_retention` and any blobs that
    /// are no longer referenced. Starred rows are never deleted.
    pub fn apply_retention_at(
        &self,
        now: chrono::DateTime<Utc>,
        limits: &RetentionLimits,
    ) -> anyhow::Result<RetentionSummary> {
        self.apply_retention_inner(now, limits, true, None, None)
    }

    pub fn apply_preview(
        &self,
        limits: &RetentionLimits,
        preview_id: &str,
        settings: Option<&Settings>,
    ) -> anyhow::Result<RetentionSummary> {
        self.apply_retention_inner(Utc::now(), limits, true, Some(preview_id), settings)
    }

    fn apply_retention_inner(
        &self,
        now: chrono::DateTime<Utc>,
        limits: &RetentionLimits,
        compute_bytes: bool,
        preview_id: Option<&str>,
        settings: Option<&Settings>,
    ) -> anyhow::Result<RetentionSummary> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        // Save and cleanup must succeed together. A changed candidate set rolls
        // back both, so a later automatic pass cannot apply unconfirmed limits.
        if let Some(settings) = settings {
            Self::write_settings(&tx, settings)?;
        }
        let (removed, summary) = self.plan_retention(&tx, now, limits, compute_bytes, None)?;
        if preview_id.is_some_and(|expected| expected != summary.preview_id) {
            anyhow::bail!("History or settings changed. Preview cleanup again.");
        }
        let delete_sql = "DELETE FROM entries WHERE id = ?1 AND starred = 0 AND deleted_at IS NULL";
        for item in &removed {
            tx.execute(delete_sql, params![item.id])?;
        }
        tx.commit()?;

        for item in &removed {
            if let Some(hash) = &item.blob_hash {
                self.remove_blob_if_unreferenced(&db, hash);
            }
        }

        Ok(summary)
    }

    /// Apply the limits saved in settings, if any are configured.
    pub fn apply_configured_retention_at(
        &self,
        now: chrono::DateTime<Utc>,
    ) -> anyhow::Result<Option<RetentionSummary>> {
        let limits = self.get_settings().retention_limits();
        if limits.is_disabled() {
            return Ok(None);
        }
        // Automatic sweeps without a size limit do not need payload sizes.
        self.apply_retention_inner(now, &limits, limits.max_bytes > 0, None, None)
            .map(Some)
    }

    /// Sweep at most once every five minutes after a capture when limits exist.
    fn maybe_apply_configured_retention(&self) {
        let now = Instant::now();
        {
            let mut last = self.last_retention_check.lock().unwrap();
            if last.is_some_and(|at| now.duration_since(at) < RETENTION_CHECK_INTERVAL) {
                return;
            }
            *last = Some(now);
        }
        if let Err(error) = self.apply_configured_retention_at(Utc::now()) {
            log::warn!("Failed to apply local retention limits: {}", error);
        }
    }

    pub fn delete_entry_at(&self, id: &str, now: chrono::DateTime<Utc>) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        let rows = db.execute(
            "UPDATE entries SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![now.to_rfc3339(), id],
        )?;
        if let Err(error) = self.purge_deleted_locked(&mut db, graveyard_cutoff(now)) {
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
        if let Err(error) = self.purge_deleted_locked(&mut db, cutoff) {
            log::warn!("Failed to purge expired graveyard entries: {}", error);
        }
        let rows = db.execute(
            "UPDATE entries SET deleted_at = NULL, restored_at = ?3
             WHERE id = ?1 AND deleted_at IS NOT NULL AND deleted_at >= ?2",
            params![id, cutoff.to_rfc3339(), now.timestamp()],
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
        if let Err(error) = self.purge_deleted_locked(&mut db, cutoff) {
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
        self.purge_deleted_locked(&mut db, cutoff)
    }

    pub fn purge_expired_graveyard_at(&self, now: chrono::DateTime<Utc>) -> anyhow::Result<usize> {
        let mut db = self.db.lock().unwrap();
        self.purge_deleted_locked(&mut db, graveyard_cutoff(now))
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

    /// Limit permanent deletion to the confirmed versions on the visible page.
    pub fn empty_graveyard(&self, confirmed: &[(String, String)]) -> anyhow::Result<usize> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let mut hashes = Vec::new();
        let mut removed = 0;
        for (id, deleted_at) in confirmed {
            let deleted: Option<Option<String>> = tx
                .query_row(
                    "DELETE FROM entries WHERE id = ?1 AND deleted_at = ?2 RETURNING blob_hash",
                    params![id, deleted_at],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(hash) = deleted {
                removed += 1;
                hashes.extend(hash);
            }
        }
        tx.commit()?;
        for hash in hashes {
            self.remove_blob_if_unreferenced(&db, &hash);
        }
        Ok(removed)
    }

    fn purge_deleted_locked(
        &self,
        db: &mut Connection,
        cutoff: chrono::DateTime<Utc>,
    ) -> anyhow::Result<usize> {
        let tx = db.transaction()?;
        let deleted = {
            let mut stmt =
                tx.prepare("DELETE FROM entries WHERE deleted_at < ?1 RETURNING blob_hash")?;
            let rows =
                stmt.query_map([cutoff.to_rfc3339()], |row| row.get::<_, Option<String>>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        tx.commit()?;
        let removed = deleted.len();
        for hash in deleted.into_iter().flatten() {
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
            // The copy made for pasting goes with its blob.
            let _ = std::fs::remove_dir_all(self.paste_files_dir.join(hash));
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

    /// Copy a stored blob into the app's private paste-files folder so another
    /// program can open it after a paste. Uses the blob hash as the folder so
    /// the same file pasted twice reuses the copy when its size is right.
    pub fn materialize_paste_file(
        &self,
        blob_hash: &str,
        file_name: &str,
    ) -> anyhow::Result<std::path::PathBuf> {
        if !copywraith_core::content::is_valid_hash(blob_hash) {
            anyhow::bail!("Invalid blob hash: {}", blob_hash);
        }
        if file_name.is_empty()
            || file_name == "."
            || file_name == ".."
            || file_name.contains(['/', '\\'])
        {
            anyhow::bail!("Invalid paste file name: {}", file_name);
        }
        let bytes = self.get_blob(blob_hash)?.ok_or_else(|| {
            anyhow::anyhow!("The shared file's data is missing from local storage")
        })?;
        let dir = self.paste_files_dir.join(blob_hash);
        let path = dir.join(file_name);
        if std::fs::read(&path).is_ok_and(|old| old == bytes) {
            // A copy used again is kept fresh, so startup cleanup does not
            // remove a file that was pasted just now.
            if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&path) {
                let _ = file.set_modified(std::time::SystemTime::now());
            }
            return Ok(path);
        }
        std::fs::create_dir_all(&dir)?;
        let temporary = dir.join(format!(".paste-{}.tmp", ulid::Ulid::generate()));
        std::fs::write(&temporary, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
        }
        // Write the complete file beside the destination and rename it over
        // the old copy, so a program still reading the old file never sees a
        // half-written one.
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(error.into());
        }
        Ok(path)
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
                        "UPDATE entries SET deleted_at = NULL, restored_at = unixepoch()
                         WHERE id = ?1 AND deleted_at IS NOT NULL AND content_hash = ?2",
                        params![id, content_hash],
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
            tx.execute(
                "UPDATE entries SET restored_at = unixepoch() WHERE id = ?1",
                [&record.id],
            )?;
            *imported += 1;
        }
        tx.commit()?;
        Ok(())
    }

    /// Count clips and payload bytes, then inspect files after releasing the
    /// database lock so a capture never waits for a directory walk.
    pub fn storage_usage(&self) -> anyhow::Result<StorageUsage> {
        let (total_entries, text_bytes, referenced) = {
            let db = self.db.lock().unwrap();
            let active_filter = if has_entries_column(&db, "deleted_at") {
                " WHERE deleted_at IS NULL"
            } else {
                ""
            };
            let count_sql = format!("SELECT COUNT(*) FROM entries{}", active_filter);
            let total_entries: i64 = db.query_row(&count_sql, [], |row| row.get(0))?;
            let text_sql = format!("SELECT COALESCE(SUM({}), 0) FROM entries", TEXT_BYTES_SQL);
            let text_bytes: i64 = db.query_row(&text_sql, [], |row| row.get(0))?;

            let mut referenced: HashMap<String, Option<i64>> = HashMap::new();
            {
                let mut stmt = db.prepare(
                    "SELECT DISTINCT blob_hash, blob_size FROM entries WHERE blob_hash IS NOT NULL",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                })?;
                for row in rows {
                    let (hash, expected_size) = row?;
                    referenced.insert(hash, expected_size);
                }
            }
            (
                total_entries.max(0) as u32,
                text_bytes.max(0) as u64,
                referenced,
            )
        };

        let mut blob_bytes = 0u64;
        let mut missing_blobs = 0u32;
        let mut corrupt_blobs = 0u32;
        for (hash, expected_size) in &referenced {
            if !copywraith_core::content::is_valid_hash(hash) {
                missing_blobs += 1;
                continue;
            }
            let path = self.blob_dir.join(hash);
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    blob_bytes = blob_bytes.saturating_add(metadata.len());
                    if let Some(expected) = expected_size {
                        if *expected >= 0 && metadata.len() != *expected as u64 {
                            corrupt_blobs += 1;
                        }
                    }
                }
                _ => missing_blobs += 1,
            }
        }

        let mut orphan_blobs = 0u32;
        let mut orphan_blob_bytes = 0u64;
        let now = std::time::SystemTime::now();
        if let Ok(entries) = std::fs::read_dir(&self.blob_dir) {
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    continue;
                };
                if name.starts_with(".tmp-") {
                    continue;
                }
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if !metadata.is_file() || referenced.contains_key(name) {
                    continue;
                }
                // A blob just renamed but not yet committed by another process
                // can look unreferenced for a moment; ignore brand-new files.
                if metadata
                    .modified()
                    .ok()
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_some_and(|age| age < Duration::from_secs(60))
                {
                    continue;
                }
                orphan_blobs += 1;
                orphan_blob_bytes = orphan_blob_bytes.saturating_add(metadata.len());
            }
        }

        let file_len = |path: &Path| -> u64 {
            std::fs::metadata(path)
                .map(|metadata| metadata.len())
                .unwrap_or(0)
        };
        let mut wal_path = self.db_path.clone().into_os_string();
        wal_path.push("-wal");
        let mut shm_path = self.db_path.clone().into_os_string();
        shm_path.push("-shm");

        Ok(StorageUsage {
            total_entries,
            text_bytes,
            blob_bytes,
            db_bytes: file_len(&self.db_path),
            wal_bytes: file_len(&std::path::PathBuf::from(wal_path)),
            shm_bytes: file_len(&std::path::PathBuf::from(shm_path)),
            missing_blobs,
            corrupt_blobs,
            orphan_blobs,
            orphan_blob_bytes,
        })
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
            "SELECT {} FROM entries
             WHERE synced = 0 AND local_only = 0 AND push_error IS NULL AND deleted_at IS NULL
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

        tx.execute(
            "UPDATE entries SET synced = 1, star_changed = 0, push_error = NULL WHERE id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Remember that the server refused this revision of an entry.
    ///
    /// Like `mark_synced_if_unchanged`, the write only applies when the row
    /// still has the `updated_at` that was pushed; a clip that changed while
    /// its push was in flight keeps its fresh state and can be tried again.
    pub fn record_push_error_if_unchanged(
        &self,
        id: &str,
        pushed_updated_at: chrono::DateTime<Utc>,
        error: &str,
    ) -> anyhow::Result<bool> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let current: Option<(String, i32)> = tx
            .query_row(
                "SELECT updated_at, synced FROM entries WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((value, synced)) = current else {
            return Ok(false);
        };
        if synced != 0 {
            return Ok(false);
        }
        let stored_updated_at = chrono::DateTime::parse_from_rfc3339(&value)
            .map_err(|error| anyhow::anyhow!("entry {id} has an unparsable updated_at ({error})"))?
            .with_timezone(&Utc);
        if stored_updated_at != pushed_updated_at {
            return Ok(false);
        }

        tx.execute(
            "UPDATE entries SET push_error = ?1 WHERE id = ?2",
            params![error, id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Clear every remembered push refusal, so the next pass retries those
    /// clips (used when the server changes or the user asks for Sync Now).
    pub fn clear_push_errors(&self) -> anyhow::Result<usize> {
        let db = self.db.lock().unwrap();
        let rows = db.execute(
            "UPDATE entries SET push_error = NULL WHERE push_error IS NOT NULL",
            [],
        )?;
        Ok(rows)
    }

    /// Number of clips the server refused as too large (HTTP 413), and number
    /// refused for another reason.
    pub fn push_error_counts(&self) -> anyhow::Result<(usize, usize)> {
        let db = self.db.lock().unwrap();
        let (too_large, total): (i64, i64) = db.query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN push_error = 'HTTP 413' THEN 1 ELSE 0 END), 0),
                COUNT(*)
             FROM entries WHERE push_error IS NOT NULL AND deleted_at IS NULL AND local_only = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let other = (total - too_large).max(0) as usize;
        Ok((too_large.max(0) as usize, other))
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
        let read_number = |key: &str| -> Option<String> {
            db.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .ok()
        };
        let retention_max_age_days = read_number("retention_max_age_days")
            .and_then(|value| value.parse().ok())
            .unwrap_or(defaults.retention_max_age_days);
        let retention_max_entries = read_number("retention_max_entries")
            .and_then(|value| value.parse().ok())
            .unwrap_or(defaults.retention_max_entries);
        let retention_max_bytes = read_number("retention_max_bytes")
            .and_then(|value| value.parse().ok())
            .unwrap_or(defaults.retention_max_bytes);
        Settings {
            server_url_primary,
            server_url_fallback,
            api_key,
            shortcut_toggle_popup,
            shortcut_starred_popup,
            shortcut_paste_plaintext,
            shizuku_clipboard_enabled,
            retention_max_age_days,
            retention_max_entries,
            retention_max_bytes,
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        Self::write_settings(&tx, settings)?;
        tx.commit()?;
        Ok(())
    }

    fn write_settings(db: &Connection, settings: &Settings) -> anyhow::Result<()> {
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
            params![if settings.shizuku_clipboard_enabled {
                "1"
            } else {
                "0"
            }],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('retention_max_age_days', ?1)",
            params![settings.retention_max_age_days.to_string()],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('retention_max_entries', ?1)",
            params![settings.retention_max_entries.to_string()],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('retention_max_bytes', ?1)",
            params![settings.retention_max_bytes.to_string()],
        )?;
        Ok(())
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

    /// Progress of a pull walk that has not reached its end yet.
    pub fn get_pending_pull(&self) -> Option<PendingPull> {
        let db = self.db.lock().unwrap();
        let value = |key: &str| -> Option<String> {
            db.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .filter(|value| !value.is_empty())
        };
        Some(PendingPull {
            top_updated_at: value("sync_pending_top_updated_at")?,
            top_id: value("sync_pending_top_id")?,
            before_updated_at: value("sync_pending_before_updated_at")?,
            before_id: value("sync_pending_before_id")?,
        })
    }

    pub fn save_pending_pull(&self, pending: &PendingPull) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        for (key, value) in [
            ("sync_pending_top_updated_at", &pending.top_updated_at),
            ("sync_pending_top_id", &pending.top_id),
            ("sync_pending_before_updated_at", &pending.before_updated_at),
            ("sync_pending_before_id", &pending.before_id),
        ] {
            tx.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn clear_pending_pull(&self) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM settings WHERE key IN ('sync_pending_top_updated_at', 'sync_pending_top_id', 'sync_pending_before_updated_at', 'sync_pending_before_id')",
            [],
        )?;
        Ok(())
    }

    /// Record a failed remote clip, incrementing its attempt count and calling
    /// `next_attempt_at` with the new count for the next retry time. Returns
    /// the new attempt count. When the table is full, adding a new entry is an
    /// error so the caller can stop before advancing past the page.
    pub fn record_failed_sync_entry(
        &self,
        entry_id: &str,
        entry_json: &str,
        error: &str,
        now: chrono::DateTime<Utc>,
        next_attempt_at: impl FnOnce(u32) -> chrono::DateTime<Utc>,
    ) -> anyhow::Result<u32> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let existing: Option<(u32, String)> = tx
            .query_row(
                "SELECT attempts, first_failed_at FROM sync_failed_entries WHERE entry_id = ?1",
                params![entry_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (attempts, first_failed_at) = match existing {
            Some((attempts, first_failed_at)) => (attempts.saturating_add(1), first_failed_at),
            None => {
                let count: i64 =
                    tx.query_row("SELECT COUNT(*) FROM sync_failed_entries", [], |row| {
                        row.get(0)
                    })?;
                if count as usize >= MAX_FAILED_SYNC_ENTRIES {
                    anyhow::bail!(
                        "failed sync entry list is full ({} entries)",
                        MAX_FAILED_SYNC_ENTRIES
                    );
                }
                (1, now.to_rfc3339())
            }
        };
        let next = next_attempt_at(attempts).to_rfc3339();
        tx.execute(
            "INSERT INTO sync_failed_entries
                (entry_id, attempts, next_attempt_at, first_failed_at, entry_json, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(entry_id) DO UPDATE SET
                attempts = excluded.attempts,
                next_attempt_at = excluded.next_attempt_at,
                entry_json = excluded.entry_json,
                last_error = excluded.last_error",
            params![entry_id, attempts, next, first_failed_at, entry_json, error],
        )?;
        tx.commit()?;
        Ok(attempts)
    }

    /// Failed clips whose retry is due (or every remembered clip when
    /// `due_by` is `None`, as Sync Now requests), oldest retry first.
    pub fn list_failed_sync_entries(
        &self,
        due_by: Option<chrono::DateTime<Utc>>,
        limit: usize,
    ) -> anyhow::Result<Vec<FailedSyncEntry>> {
        let db = self.db.lock().unwrap();
        let limit = limit.min(MAX_FAILED_SYNC_ENTRIES) as i64;
        let due = due_by.map(|due| due.to_rfc3339());
        let mut stmt = db.prepare(
            "SELECT entry_id, attempts, next_attempt_at, first_failed_at, entry_json, last_error
             FROM sync_failed_entries
             WHERE ?1 IS NULL OR next_attempt_at <= ?1
             ORDER BY next_attempt_at ASC, entry_id ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![due, limit], |row| {
            Ok(FailedSyncEntry {
                entry_id: row.get(0)?,
                attempts: row.get(1)?,
                next_attempt_at: row.get(2)?,
                first_failed_at: row.get(3)?,
                entry_json: row.get(4)?,
                last_error: row.get(5)?,
            })
        })?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    }

    pub fn remove_failed_sync_entry(&self, entry_id: &str) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM sync_failed_entries WHERE entry_id = ?1",
            params![entry_id],
        )?;
        Ok(())
    }

    pub fn clear_sync_watermark(&self) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM settings WHERE key IN ('sync_watermark_updated_at', 'sync_watermark_id', 'sync_last_seen_server_id', 'sync_pending_top_updated_at', 'sync_pending_top_id', 'sync_pending_before_updated_at', 'sync_pending_before_id')",
            [],
        )?;
        db.execute("DELETE FROM sync_failed_entries", [])?;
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

    fn insert_text(storage: &LocalStorage, text: &str) -> ClipboardEntry {
        let flavors = text_flavors(text);
        let hash = flavors.payload_hash(ContentType::Text, None);
        storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap()
    }

    fn search_texts(storage: &LocalStorage, query: &str, limit: u32, offset: u32) -> Vec<String> {
        storage
            .get_entries(limit, offset, false, Some(query))
            .unwrap()
            .iter()
            .map(|entry| entry.best_plain_text().unwrap_or_default())
            .collect()
    }

    fn search_result_texts(
        storage: &LocalStorage,
        query: &str,
        limit: u32,
        offset: u32,
    ) -> (Vec<String>, bool) {
        let result = storage
            .get_entries_with_search(limit, offset, false, Some(query))
            .unwrap();
        let texts = result
            .entries
            .iter()
            .map(|entry| entry.best_plain_text().unwrap_or_default())
            .collect();
        (texts, result.approximate_search)
    }

    #[test]
    fn search_finds_one_edit_typos_only_when_exact_matches_are_empty() {
        let (_dir, storage) = temp_storage();
        insert_text(&storage, "ferries leave at eight");

        for typo in ["ferriess", "farries", "feries", "ferreis"] {
            let (texts, approximate) = search_result_texts(&storage, typo, 10, 0);
            assert!(
                approximate,
                "query {typo} should report approximate results"
            );
            assert_eq!(
                texts,
                vec!["ferries leave at eight".to_string()],
                "query {typo}"
            );
        }

        // Exact matches win; a similar word is not mixed into them.
        insert_text(&storage, "furry friend");
        let (texts, approximate) = search_result_texts(&storage, "ferries", 10, 0);
        assert!(!approximate);
        assert_eq!(texts, vec!["ferries leave at eight".to_string()]);
        let (texts, approximate) = search_result_texts(&storage, "furry", 10, 0);
        assert!(!approximate);
        assert_eq!(texts, vec!["furry friend".to_string()]);
    }

    #[test]
    fn typo_search_prefilter_keeps_a_transposition_across_the_middle() {
        let (_dir, storage) = temp_storage();
        insert_text(&storage, "garden gate");
        // Middle split of "gadren" is gad/ren, neither in the clip; swapping
        // the boundary letters back gives garden, which the prefilter allows.
        let (texts, approximate) = search_result_texts(&storage, "gadren", 10, 0);
        assert!(approximate);
        assert_eq!(texts, vec!["garden gate".to_string()]);
    }

    #[test]
    fn typo_search_ignores_short_queries_and_wildcards_stay_literal() {
        let (_dir, storage) = temp_storage();
        insert_text(&storage, "garden gate");
        insert_text(&storage, "100% off");
        insert_text(&storage, "under_score");

        assert!(search_texts(&storage, "abc", 10, 0).is_empty());
        // A five-letter missing-letter typo is below the fallback threshold.
        assert!(search_texts(&storage, "gardn", 10, 0).is_empty());
        // Six letters is enough for a swapped pair.
        assert_eq!(
            search_texts(&storage, "gardne", 10, 0),
            vec!["garden gate".to_string()]
        );
        assert_eq!(
            search_texts(&storage, "100%", 10, 0),
            vec!["100% off".to_string()]
        );
        assert_eq!(
            search_texts(&storage, "_", 10, 0),
            vec!["under_score".to_string()]
        );
        assert!(
            search_texts(&storage, "____", 10, 0).is_empty(),
            "wildcard characters in a query must not match arbitrary text"
        );
    }

    #[test]
    fn typo_search_pages_through_fuzzy_matches() {
        let (_dir, storage) = temp_storage();
        let first = insert_text(&storage, "ferries leave at eight");
        let second = insert_text(&storage, "ferries wait at nine");
        // Ensure a deterministic newest-first order across fast inserts.
        let db = storage.db.lock().unwrap();
        db.execute(
            "UPDATE entries SET updated_at = '2026-07-01T12:00:00Z' WHERE id = ?1",
            params![first.id],
        )
        .unwrap();
        db.execute(
            "UPDATE entries SET updated_at = '2026-07-01T11:00:00Z' WHERE id = ?1",
            params![second.id],
        )
        .unwrap();
        drop(db);

        let (texts, approximate) = search_result_texts(&storage, "ferriess", 10, 0);
        assert!(approximate);
        assert_eq!(
            texts,
            vec![
                "ferries leave at eight".to_string(),
                "ferries wait at nine".to_string()
            ]
        );
        let (texts, approximate) = search_result_texts(&storage, "ferriess", 1, 1);
        assert!(approximate);
        assert_eq!(texts, vec!["ferries wait at nine".to_string()]);

        // An offset past exact matches stays empty and not approximate.
        let (texts, approximate) = search_result_texts(&storage, "ferries leave", 1, 1);
        assert!(!approximate);
        assert!(texts.is_empty());
    }

    #[test]
    fn typo_search_respects_starred_only() {
        let (_dir, storage) = temp_storage();
        let starred = insert_text(&storage, "ferries leave at eight");
        insert_text(&storage, "ferries wait at nine");
        storage.toggle_star(&starred.id).unwrap();

        let result = storage
            .get_entries_with_search(10, 0, true, Some("ferriess"))
            .unwrap();
        assert!(result.approximate_search);
        assert_eq!(result.entries.len(), 1);
        assert_eq!(
            result.entries[0].best_plain_text().as_deref(),
            Some("ferries leave at eight")
        );
    }

    fn set_updated_at(storage: &LocalStorage, id: &str, when: chrono::DateTime<Utc>) {
        storage
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET updated_at = ?1 WHERE id = ?2",
                params![when.to_rfc3339(), id],
            )
            .unwrap();
    }

    #[test]
    fn effective_sensitive_combines_detection_and_the_local_answer() {
        for (stored, answer, detected, expected) in [
            (false, None, false, false),
            (true, None, false, true),
            (false, None, true, true),
            (true, None, true, true),
            (false, Some(false), true, false),
            (true, Some(false), true, false),
            (false, Some(true), false, true),
            (true, Some(true), false, true),
        ] {
            assert_eq!(
                effective_sensitive(stored, answer, detected),
                expected,
                "stored={stored} answer={answer:?} detected={detected}"
            );
        }
    }

    #[test]
    fn a_sensitive_answer_survives_rereading_heuristic_text() {
        let (_dir, storage) = temp_storage();
        let entry = insert_text(&storage, "password=hunter2");
        assert!(entry.sensitive, "the test text must start out detected");

        assert!(storage.set_sensitive_override(&entry.id, false).unwrap());
        let stored = storage.get_entry(&entry.id).unwrap().unwrap();
        assert!(!stored.sensitive);

        drop(storage);
        let reopened = LocalStorage::new(_dir.path()).unwrap();
        assert!(!reopened.get_entry(&entry.id).unwrap().unwrap().sensitive);
    }

    #[test]
    fn marking_ordinary_text_sensitive_survives_reopening() {
        let (_dir, storage) = temp_storage();
        let entry = insert_text(&storage, "ordinary meeting note");
        assert!(!entry.sensitive);

        assert!(storage.set_sensitive_override(&entry.id, true).unwrap());
        assert!(storage.get_entry(&entry.id).unwrap().unwrap().sensitive);

        drop(storage);
        let reopened = LocalStorage::new(_dir.path()).unwrap();
        assert!(reopened.get_entry(&entry.id).unwrap().unwrap().sensitive);
    }

    #[test]
    fn a_sensitive_answer_is_device_local_and_does_not_requeue_sync() {
        let (_dir, storage) = temp_storage();
        let entry = insert_text(&storage, "password=hunter2");
        assert!(storage
            .mark_synced_if_unchanged(&entry.id, entry.updated_at)
            .unwrap());
        let before = storage.get_entry(&entry.id).unwrap().unwrap();

        assert!(storage.set_sensitive_override(&entry.id, false).unwrap());

        let after = storage.get_entry(&entry.id).unwrap().unwrap();
        assert_eq!(after.updated_at, before.updated_at);
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
    }

    #[test]
    fn repeated_copies_and_pulls_keep_the_answer_with_that_clip() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("password=hunter2");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();
        assert!(storage.set_sensitive_override(&entry.id, false).unwrap());

        // Copying exactly the same clip again only moves the row; it must not
        // discard the person's answer.
        assert!(storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .is_none());
        assert!(!storage.get_entry(&entry.id).unwrap().unwrap().sensitive);

        // Pulling the same payload under the server's id is idempotent too.
        assert!(!storage
            .insert_remote_entry(
                RemoteEntryIdentity {
                    id: "01JQZ0R00000000000000000S1",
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
        assert!(!storage.get_entry(&entry.id).unwrap().unwrap().sensitive);
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 1);
    }

    #[test]
    fn a_sensitive_answer_does_not_leak_to_a_different_clip() {
        let (_dir, storage) = temp_storage();
        let first = insert_text(&storage, "password=hunter2");
        assert!(storage.set_sensitive_override(&first.id, false).unwrap());

        let similar = insert_text(&storage, "password=hunter3");
        let ordinary = insert_text(&storage, "ordinary note");

        assert!(storage.get_entry(&similar.id).unwrap().unwrap().sensitive);
        assert!(!storage.get_entry(&ordinary.id).unwrap().unwrap().sensitive);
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
    fn stars_queued_before_the_upgrade_are_still_pushed() {
        let (dir, storage) = temp_storage();
        let copy = |text: &str| {
            let flavors = text_flavors(text);
            let hash = flavors.payload_hash(ContentType::Text, None);
            storage
                .insert_entry(ContentType::Text, &flavors, None, &hash, None)
                .unwrap()
        };
        let [recopied, starred, synced] =
            ["recopied", "starred", "synced"].map(|text| copy(text).unwrap().id);
        std::thread::sleep(std::time::Duration::from_millis(2));
        copy("recopied");
        for id in [&starred, &synced] {
            storage.toggle_star(id).unwrap();
        }
        let pushed = storage.get_entry(&synced).unwrap().unwrap().updated_at;
        assert!(storage.mark_synced_if_unchanged(&synced, pushed).unwrap());
        // The database as an older version left it.
        storage
            .db
            .lock()
            .unwrap()
            .execute_batch("ALTER TABLE entries DROP COLUMN star_changed;")
            .unwrap();
        drop(storage);

        let upgraded = LocalStorage::new(dir.path()).unwrap();

        assert_eq!(upgraded.star_to_push(&recopied).unwrap(), None);
        assert_eq!(upgraded.star_to_push(&starred).unwrap(), Some(true));
        assert_eq!(upgraded.star_to_push(&synced).unwrap(), None);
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
    fn paste_files_live_under_data_and_are_cleaned_with_their_entry_or_age() {
        let (dir, storage) = temp_storage();
        let bytes = b"shared file bytes";
        let hash = copywraith_core::content::hash_bytes(bytes);
        let flavors = ClipboardFlavors {
            file_list: Some(vec!["report.pdf".into()]),
            ..Default::default()
        };
        let content_hash = flavors.payload_hash(ContentType::File, Some(&hash));
        let entry = storage
            .insert_entry(
                ContentType::File,
                &flavors,
                Some(bytes),
                &content_hash,
                None,
            )
            .unwrap()
            .unwrap();

        let pasted = storage.materialize_paste_file(&hash, "report.pdf").unwrap();
        assert!(pasted.starts_with(dir.path().join("paste-files").join(&hash)));
        assert_eq!(std::fs::read(&pasted).unwrap(), bytes);

        // A changed copy of the same size is replaced by the original bytes.
        std::fs::write(&pasted, b"changed same size").unwrap();
        assert_eq!(
            storage.materialize_paste_file(&hash, "report.pdf").unwrap(),
            pasted
        );
        assert_eq!(std::fs::read(&pasted).unwrap(), bytes);

        // Using a day-old copy again refreshes it, so the next start keeps it.
        let almost_old = std::time::SystemTime::now() - std::time::Duration::from_secs(23 * 3600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&pasted)
            .unwrap()
            .set_modified(almost_old)
            .unwrap();
        assert_eq!(
            storage.materialize_paste_file(&hash, "report.pdf").unwrap(),
            pasted
        );
        assert!(std::fs::metadata(&pasted)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .is_ok_and(|age| age < std::time::Duration::from_secs(60)));

        // Make the copy stale, then reopen: startup removes it.
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(25 * 3600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&pasted)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        drop(storage);
        let storage = LocalStorage::new(dir.path()).unwrap();
        assert!(
            !pasted.exists(),
            "a copy older than a day is removed at start"
        );

        // Materialising again and deleting the entry removes both copy and blob.
        let pasted = storage.materialize_paste_file(&hash, "report.pdf").unwrap();
        assert!(pasted.exists());
        assert!(storage.delete_entry(&entry.id).unwrap());
        assert!(storage.delete_entry_permanently(&entry.id).unwrap());
        assert!(!pasted.exists(), "the paste copy goes with its entry");
        assert!(!dir.path().join("blobs").join(&hash).exists());

        // A copy whose blob disappeared is also removed at start.
        let orphan_bytes = b"orphan bytes";
        let orphan_hash = copywraith_core::content::hash_bytes(orphan_bytes);
        let flavors = ClipboardFlavors {
            file_list: Some(vec!["orphan.txt".into()]),
            ..Default::default()
        };
        let content_hash = flavors.payload_hash(ContentType::File, Some(&orphan_hash));
        storage
            .insert_entry(
                ContentType::File,
                &flavors,
                Some(orphan_bytes),
                &content_hash,
                None,
            )
            .unwrap();
        let orphan = storage
            .materialize_paste_file(&orphan_hash, "orphan.txt")
            .unwrap();
        std::fs::remove_file(dir.path().join("blobs").join(&orphan_hash)).unwrap();
        drop(storage);
        let _storage = LocalStorage::new(dir.path()).unwrap();
        assert!(
            !orphan.exists(),
            "a copy without its blob is removed at start"
        );
    }

    #[test]
    fn refused_push_errors_are_skipped_and_cleared_by_changes_or_sync_now() {
        let (_dir, storage) = temp_storage();
        let flavors = text_flavors("refused clip");
        let hash = flavors.payload_hash(ContentType::Text, None);
        let entry = storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();

        // A push for an older revision must not mark the changed clip.
        let pushed = entry.updated_at;
        std::thread::sleep(std::time::Duration::from_millis(2));
        storage.toggle_star(&entry.id).unwrap();
        let changed = storage.get_entry(&entry.id).unwrap().unwrap();
        assert!(!storage
            .record_push_error_if_unchanged(&entry.id, pushed, "HTTP 413")
            .unwrap());
        assert!(storage
            .record_push_error_if_unchanged(&entry.id, changed.updated_at, "HTTP 413")
            .unwrap());
        assert_eq!(storage.push_error_counts().unwrap(), (1, 0));
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
        assert_eq!(storage.clear_push_errors().unwrap(), 1);
        assert_eq!(storage.push_error_counts().unwrap(), (0, 0));
        assert_eq!(storage.get_unsynced_entries().unwrap().len(), 1);

        // Re-copying the same content clears its remembered refusal too.
        assert!(storage
            .record_push_error_if_unchanged(&entry.id, changed.updated_at, "HTTP 400")
            .unwrap());
        assert_eq!(storage.push_error_counts().unwrap(), (0, 1));
        assert!(storage.get_unsynced_entries().unwrap().is_empty());
        storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap();
        assert_eq!(storage.get_unsynced_entries().unwrap().len(), 1);
    }

    #[test]
    fn fifty_refused_clips_do_not_hide_later_clips() {
        let (_dir, storage) = temp_storage();
        let mut refused = Vec::new();
        for index in 0..52 {
            let flavors = text_flavors(&format!("refused {index}"));
            let hash = flavors.payload_hash(ContentType::Text, None);
            let entry = storage
                .insert_entry(ContentType::Text, &flavors, None, &hash, None)
                .unwrap()
                .unwrap();
            refused.push(entry);
        }
        for entry in &refused {
            storage
                .record_push_error_if_unchanged(&entry.id, entry.updated_at, "HTTP 413")
                .unwrap();
        }
        for index in 0..3 {
            let text = format!("later {index}");
            let flavors = text_flavors(&text);
            let hash = flavors.payload_hash(ContentType::Text, None);
            storage
                .insert_entry(ContentType::Text, &flavors, None, &hash, None)
                .unwrap();
        }
        let queued = storage.get_unsynced_entries().unwrap();
        assert_eq!(queued.len(), 3);
        assert!(queued
            .iter()
            .all(|entry| entry.best_plain_text().unwrap().starts_with("later")));
    }

    #[test]
    fn an_existing_database_gains_the_push_error_column_without_losing_rows() {
        let (dir, storage) = temp_storage();
        let flavors = text_flavors("kept across migration");
        let hash = flavors.payload_hash(ContentType::Text, None);
        storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, None)
            .unwrap()
            .unwrap();
        drop(storage);

        let db_path = dir.path().join("copywraith.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute("ALTER TABLE entries DROP COLUMN push_error", [])
                .unwrap();
        }
        let reopened = LocalStorage::new(dir.path()).unwrap();
        assert!(has_entries_column(
            &reopened.db.lock().unwrap(),
            "push_error"
        ));
        let entries = reopened.get_entries(10, 0, false, None).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].best_plain_text().as_deref(),
            Some("kept across migration")
        );
        assert_eq!(reopened.get_unsynced_entries().unwrap().len(), 1);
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

    #[test]
    fn retention_age_limit_removes_only_unstarred_clips() {
        let (_dir, storage) = temp_storage();
        let now = ts("2026-06-01T12:00:00Z");
        let old_unstarred = insert_text(&storage, "old unstarred");
        let old_starred = insert_text(&storage, "old starred");
        let recent = insert_text(&storage, "recent");
        set_updated_at(
            &storage,
            &old_unstarred.id,
            now - chrono::Duration::days(40),
        );
        set_updated_at(&storage, &old_starred.id, now - chrono::Duration::days(40));
        set_updated_at(&storage, &recent.id, now - chrono::Duration::days(1));
        storage.set_starred(&old_starred.id, true).unwrap();

        let limits = RetentionLimits {
            max_age_days: 30,
            max_entries: 0,
            max_bytes: 0,
        };
        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 1);
        assert_eq!(preview.removed_bytes, "old unstarred".len() as u64);
        assert_eq!(preview.kept_unstarred_entries, 1);
        assert_eq!(preview.kept_starred_entries, 1);

        let applied = storage.apply_retention_at(now, &limits).unwrap();
        assert_eq!(applied, preview);
        assert!(storage.get_entry(&old_unstarred.id).unwrap().is_none());
        assert!(storage.get_entry(&old_starred.id).unwrap().unwrap().starred);
        assert!(storage.get_entry(&recent.id).unwrap().is_some());
    }

    #[test]
    fn retention_entry_limit_keeps_newest_and_every_starred_clip() {
        let (_dir, storage) = temp_storage();
        let now = ts("2026-06-01T12:00:00Z");
        let starred_old = insert_text(&storage, "starred one");
        let oldest = insert_text(&storage, "oldest");
        let older = insert_text(&storage, "older");
        let newer = insert_text(&storage, "newer");
        let newest = insert_text(&storage, "newest");
        set_updated_at(&storage, &starred_old.id, now - chrono::Duration::days(5));
        set_updated_at(&storage, &oldest.id, now - chrono::Duration::days(4));
        set_updated_at(&storage, &older.id, now - chrono::Duration::days(3));
        set_updated_at(&storage, &newer.id, now - chrono::Duration::days(2));
        set_updated_at(&storage, &newest.id, now - chrono::Duration::days(1));
        storage.set_starred(&starred_old.id, true).unwrap();

        let limits = RetentionLimits {
            max_age_days: 0,
            max_entries: 2,
            max_bytes: 0,
        };
        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 2);
        assert_eq!(
            preview.removed_bytes,
            ("oldest".len() + "older".len()) as u64
        );
        assert_eq!(preview.kept_unstarred_entries, 2);
        assert_eq!(preview.kept_starred_entries, 1);

        assert_eq!(storage.apply_retention_at(now, &limits).unwrap(), preview);
        assert!(storage.get_entry(&oldest.id).unwrap().is_none());
        assert!(storage.get_entry(&older.id).unwrap().is_none());
        assert!(storage.get_entry(&newer.id).unwrap().is_some());
        assert!(storage.get_entry(&newest.id).unwrap().is_some());
        assert!(storage.get_entry(&starred_old.id).unwrap().is_some());
    }

    #[test]
    fn retention_byte_limit_spares_starred_blob_and_removes_unreferenced_blob() {
        let (dir, storage) = temp_storage();
        let now = ts("2026-06-01T12:00:00Z");
        let bytes_a = vec![0x41u8; 100];
        let bytes_b = vec![0x42u8; 60];
        let bytes_c = vec![0x43u8; 40];
        let hash_a = copywraith_core::content::hash_bytes(&bytes_a);
        let hash_b = copywraith_core::content::hash_bytes(&bytes_b);
        let hash_c = copywraith_core::content::hash_bytes(&bytes_c);
        let insert_image = |bytes: &[u8], hash: &str| {
            storage
                .insert_entry(
                    ContentType::Image,
                    &ClipboardFlavors::default(),
                    Some(bytes),
                    hash,
                    None,
                )
                .unwrap()
                .unwrap()
        };
        let starred_a = insert_image(&bytes_a, &hash_a);
        let unstarred_b = insert_image(&bytes_b, &hash_b);
        let unstarred_c = insert_image(&bytes_c, &hash_c);
        storage.set_starred(&starred_a.id, true).unwrap();
        set_updated_at(&storage, &starred_a.id, now - chrono::Duration::hours(3));
        set_updated_at(&storage, &unstarred_b.id, now - chrono::Duration::hours(2));
        set_updated_at(&storage, &unstarred_c.id, now - chrono::Duration::hours(1));

        let limits = RetentionLimits {
            max_age_days: 0,
            max_entries: 0,
            max_bytes: 70,
        };
        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 1);
        assert_eq!(preview.removed_bytes, 60);
        assert_eq!(preview.kept_unstarred_entries, 1);
        assert_eq!(preview.kept_unstarred_bytes, 40);
        assert_eq!(preview.kept_starred_entries, 1);

        assert_eq!(storage.apply_retention_at(now, &limits).unwrap(), preview);
        assert!(storage.get_entry(&starred_a.id).unwrap().is_some());
        assert!(storage.get_entry(&unstarred_b.id).unwrap().is_none());
        assert!(storage.get_entry(&unstarred_c.id).unwrap().is_some());
        assert!(dir.path().join("blobs").join(&hash_a).exists());
        assert!(!dir.path().join("blobs").join(&hash_b).exists());
        assert!(dir.path().join("blobs").join(&hash_c).exists());
    }

    #[test]
    fn retention_never_removes_starred_clips_even_with_tiny_limits() {
        let (_dir, storage) = temp_storage();
        let now = ts("2026-06-01T12:00:00Z");
        let mut ids = Vec::new();
        for index in 0..3 {
            let entry = insert_text(&storage, &format!("bound spirit {index}"));
            storage.set_starred(&entry.id, true).unwrap();
            set_updated_at(
                &storage,
                &entry.id,
                now - chrono::Duration::days(100 + index),
            );
            ids.push(entry.id);
        }

        let limits = RetentionLimits {
            max_age_days: 1,
            max_entries: 1,
            max_bytes: 1,
        };
        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 0);
        assert_eq!(preview.kept_unstarred_entries, 0);
        assert_eq!(preview.kept_starred_entries, 3);
        storage.apply_retention_at(now, &limits).unwrap();
        for id in ids {
            assert!(storage.get_entry(&id).unwrap().unwrap().starred);
        }
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 3);
    }

    #[test]
    fn retention_is_disabled_by_default_and_settings_round_trip() {
        let (_dir, storage) = temp_storage();
        let first = insert_text(&storage, "first clip");
        insert_text(&storage, "second clip");
        let now = ts("2026-06-01T12:00:00Z");
        set_updated_at(&storage, &first.id, now - chrono::Duration::days(1000));

        let disabled = RetentionLimits::default();
        let preview = storage.preview_retention_at(now, &disabled).unwrap();
        assert_eq!(preview.removed_entries, 0);
        assert_eq!(preview.kept_unstarred_entries, 2);
        storage.apply_retention_at(now, &disabled).unwrap();
        assert!(storage.get_entry(&first.id).unwrap().is_some());

        let settings = Settings {
            retention_max_age_days: 30,
            retention_max_entries: 500,
            retention_max_bytes: 5 * 1024 * 1024,
            ..Settings::default()
        };
        storage.save_settings(&settings).unwrap();
        let loaded = storage.get_settings();
        assert_eq!(loaded.retention_max_age_days, 30);
        assert_eq!(loaded.retention_max_entries, 500);
        assert_eq!(loaded.retention_max_bytes, 5 * 1024 * 1024);
        assert_eq!(loaded.retention_limits().max_age_days, 30);
    }

    #[test]
    fn configured_retention_runs_on_startup_and_after_new_clips() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let old_id = {
            let storage = LocalStorage::new(dir.path()).unwrap();
            let old = insert_text(&storage, "old entry");
            set_updated_at(&storage, &old.id, now - chrono::Duration::days(40));
            let recent = insert_text(&storage, "recent entry");
            storage
                .save_settings(&Settings {
                    retention_max_age_days: 30,
                    ..Settings::default()
                })
                .unwrap();
            assert!(storage.get_entry(&recent.id).unwrap().is_some());
            old.id
        };

        let storage = LocalStorage::new(dir.path()).unwrap();
        assert!(storage.get_entry(&old_id).unwrap().is_none());
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 1);

        // The five-minute sweep throttle can be reset in tests to observe the
        // insert-triggered path immediately.
        drop(storage);
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(dir.path()).unwrap();
        storage
            .save_settings(&Settings {
                retention_max_entries: 2,
                ..Settings::default()
            })
            .unwrap();
        *storage.last_retention_check.lock().unwrap() = None;
        let first = insert_text(&storage, "first kept");
        let second = insert_text(&storage, "second kept");
        set_updated_at(&storage, &first.id, now - chrono::Duration::hours(2));
        set_updated_at(&storage, &second.id, now - chrono::Duration::hours(1));
        *storage.last_retention_check.lock().unwrap() = None;
        let third = insert_text(&storage, "newest kept");
        assert!(storage.get_entry(&first.id).unwrap().is_none());
        assert!(storage.get_entry(&second.id).unwrap().is_some());
        assert!(storage.get_entry(&third.id).unwrap().is_some());
        assert_eq!(storage.get_entries(10, 0, false, None).unwrap().len(), 2);
    }

    #[test]
    fn an_oversized_clip_does_not_take_other_clips_with_it() {
        let now = ts("2026-06-01T12:00:00Z");
        let limits = RetentionLimits {
            max_age_days: 0,
            max_entries: 0,
            max_bytes: 200,
        };

        // Newest clip alone is larger than the budget: it stays, and the older
        // small clips that fit the budget stay too.
        let (_dir, storage) = temp_storage();
        let mut smalls = Vec::new();
        for index in 0..5 {
            let entry = insert_text(&storage, &format!("small{index}"));
            set_updated_at(
                &storage,
                &entry.id,
                now - chrono::Duration::hours(10 - index),
            );
            smalls.push(entry.id);
        }
        let huge = insert_text(&storage, &"x".repeat(300));
        set_updated_at(&storage, &huge.id, now);
        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 0);
        assert_eq!(preview.kept_unstarred_entries, 6);
        storage.apply_retention_at(now, &limits).unwrap();
        assert!(storage.get_entry(&huge.id).unwrap().is_some());
        for id in smalls {
            assert!(storage.get_entry(&id).unwrap().is_some());
        }

        // A large clip in the middle is removed; the small clips before and
        // after it stay.
        let (_dir, storage) = temp_storage();
        let oldest = insert_text(&storage, "old small");
        set_updated_at(&storage, &oldest.id, now - chrono::Duration::hours(3));
        let middle = insert_text(&storage, &"m".repeat(300));
        set_updated_at(&storage, &middle.id, now - chrono::Duration::hours(2));
        let newest = insert_text(&storage, "new small");
        set_updated_at(&storage, &newest.id, now - chrono::Duration::hours(1));
        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 1);
        assert_eq!(preview.kept_unstarred_entries, 2);
        storage.apply_retention_at(now, &limits).unwrap();
        assert!(storage.get_entry(&oldest.id).unwrap().is_some());
        assert!(storage.get_entry(&middle.id).unwrap().is_none());
        assert!(storage.get_entry(&newest.id).unwrap().is_some());

        // Every clip is larger than the budget: keep only the newest one.
        let (_dir, storage) = temp_storage();
        let mut ids = Vec::new();
        for index in 0..3 {
            let entry = insert_text(&storage, &format!("{}{index}", "z".repeat(300)));
            set_updated_at(
                &storage,
                &entry.id,
                now - chrono::Duration::hours(5 - index),
            );
            ids.push(entry.id);
        }
        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 2);
        assert_eq!(preview.kept_unstarred_entries, 1);
        storage.apply_retention_at(now, &limits).unwrap();
        assert!(storage.get_entry(&ids[0]).unwrap().is_none());
        assert!(storage.get_entry(&ids[1]).unwrap().is_none());
        assert!(storage.get_entry(&ids[2]).unwrap().is_some());
    }

    #[test]
    fn unsynced_clips_are_kept_only_when_a_server_is_configured() {
        let now = ts("2026-06-01T12:00:00Z");
        let limits = RetentionLimits {
            max_age_days: 30,
            max_entries: 0,
            max_bytes: 0,
        };
        let (_dir, storage) = temp_storage();
        storage
            .save_settings(&Settings {
                server_url_primary: "http://192.0.2.10:3742".to_string(),
                ..Settings::default()
            })
            .unwrap();
        let unsynced = insert_text(&storage, "only here so far");
        let synced = insert_text(&storage, "already on the server");
        let unsynced_old = insert_text(&storage, "waiting for a retry");
        {
            let db = storage.db.lock().unwrap();
            db.execute(
                "UPDATE entries SET synced = 0, updated_at = ?1 WHERE id = ?2",
                params![(now - chrono::Duration::days(40)).to_rfc3339(), unsynced.id],
            )
            .unwrap();
            db.execute(
                "UPDATE entries SET synced = 1, updated_at = ?1 WHERE id = ?2",
                params![(now - chrono::Duration::days(40)).to_rfc3339(), synced.id],
            )
            .unwrap();
            db.execute(
                "UPDATE entries SET synced = 0, updated_at = ?1 WHERE id = ?2",
                params![
                    (now - chrono::Duration::days(40)).to_rfc3339(),
                    unsynced_old.id
                ],
            )
            .unwrap();
        }

        let preview = storage.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 1);
        assert_eq!(preview.kept_unsynced_entries, 2);
        assert_eq!(preview.kept_unstarred_entries, 0);

        // The preview can be told about a server typed into Settings before it
        // is saved.
        let without_server = storage
            .preview_retention_with_server_state_at(now, &limits, Some(false))
            .unwrap();
        assert_eq!(without_server.removed_entries, 3);
        assert_eq!(without_server.kept_unsynced_entries, 0);

        storage.apply_retention_at(now, &limits).unwrap();
        assert!(storage.get_entry(&unsynced.id).unwrap().is_some());
        assert!(storage.get_entry(&unsynced_old.id).unwrap().is_some());
        assert!(storage.get_entry(&synced.id).unwrap().is_none());

        // Without a configured server the limits apply to every unstarred row.
        let (_dir, local) = temp_storage();
        let first = insert_text(&local, "first offline clip");
        let second = insert_text(&local, "second offline clip");
        set_updated_at(&local, &first.id, now - chrono::Duration::days(40));
        set_updated_at(&local, &second.id, now - chrono::Duration::days(40));
        let preview = local.preview_retention_at(now, &limits).unwrap();
        assert_eq!(preview.removed_entries, 2);
        assert_eq!(preview.kept_unsynced_entries, 0);
        local.apply_retention_at(now, &limits).unwrap();
        assert!(local.get_entry(&first.id).unwrap().is_none());
        assert!(local.get_entry(&second.id).unwrap().is_none());
    }

    #[test]
    fn storage_usage_reports_counts_and_sizes() {
        let (_dir, storage) = temp_storage();
        let plain = insert_text(&storage, "plain text");
        insert_text(&storage, "password: invented-secret");
        let bytes = b"\x89PNG\r\n\x1a\n invented picture bytes";
        let blob_hash = copywraith_core::content::hash_bytes(bytes);
        storage
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(bytes),
                &blob_hash,
                None,
            )
            .unwrap()
            .unwrap();

        let usage = storage.storage_usage().unwrap();
        assert_eq!(usage.total_entries, 3);
        assert_eq!(
            usage.text_bytes,
            ("plain text".len() + "password: invented-secret".len()) as u64
        );
        assert_eq!(usage.blob_bytes, bytes.len() as u64);
        assert!(usage.db_bytes > 0);
        assert!(usage.wal_bytes > 0);
        assert_eq!(usage.missing_blobs, 0);
        assert_eq!(usage.corrupt_blobs, 0);
        assert_eq!(usage.orphan_blobs, 0);
        assert!(storage.get_entry(&plain.id).unwrap().is_some());
    }

    #[test]
    fn storage_usage_reports_missing_damaged_and_old_leftover_files_only() {
        let (dir, storage) = temp_storage();
        let insert_image = |bytes: &[u8]| {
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
        let bytes_a = b"missing image payload";
        let bytes_b = b"truncated image payload";
        let bytes_c = b"healthy image payload";
        let hash_a = copywraith_core::content::hash_bytes(bytes_a);
        let hash_b = copywraith_core::content::hash_bytes(bytes_b);
        insert_image(bytes_a);
        insert_image(bytes_b);
        insert_image(bytes_c);

        let blob_dir = dir.path().join("blobs");
        std::fs::remove_file(blob_dir.join(&hash_a)).unwrap();
        std::fs::write(blob_dir.join(&hash_b), b"short").unwrap();
        let old_orphan = blob_dir.join("old-orphan");
        std::fs::write(&old_orphan, b"orphan!").unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&old_orphan)
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(120)),
        )
        .unwrap();
        drop(file);
        std::fs::write(blob_dir.join("fresh-orphan"), b"not committed yet").unwrap();
        std::fs::write(blob_dir.join(".tmp-in-progress"), b"ignored").unwrap();

        let usage = storage.storage_usage().unwrap();
        assert_eq!(usage.total_entries, 3);
        assert_eq!(usage.blob_bytes, 5 + bytes_c.len() as u64);
        assert_eq!(usage.missing_blobs, 1);
        assert_eq!(usage.corrupt_blobs, 1);
        assert_eq!(usage.orphan_blobs, 1);
        assert_eq!(usage.orphan_blob_bytes, 7);
    }

    #[test]
    fn storage_usage_does_not_count_graveyard_rows_or_hold_the_lock_during_file_checks() {
        let (_dir, storage) = temp_storage();
        {
            let db = storage.db.lock().unwrap();
            ensure_entries_column(&db, "deleted_at", "TEXT").unwrap();
        }
        let active = insert_text(&storage, "active clip");
        let deleted = insert_text(&storage, "deleted clip");
        storage
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET deleted_at = '2026-01-01T00:00:00+00:00' WHERE id = ?1",
                params![deleted.id],
            )
            .unwrap();

        let usage = storage.storage_usage().unwrap();
        assert_eq!(usage.total_entries, 1);
        assert_eq!(
            usage.text_bytes,
            ("active clip".len() + "deleted clip".len()) as u64
        );
        assert!(storage.get_entry(&active.id).unwrap().is_some());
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

        assert_eq!(
            storage
                .empty_graveyard(&[(entry_b.id.clone(), deleted_at.to_rfc3339())])
                .unwrap(),
            1
        );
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

    #[test]
    fn graveyard_confirmation_excludes_unseen_and_redeleted_clips() {
        let (_dir, storage) = temp_storage();
        for i in 0..101 {
            let e = insert_text(&storage, &format!("deleted {i}"));
            storage.delete_entry(&e.id).unwrap();
        }
        let confirmed: Vec<_> = storage
            .get_deleted_entries(100)
            .unwrap()
            .into_iter()
            .map(|d| (d.entry.id, d.deleted_at.to_rfc3339()))
            .collect();
        let id = &confirmed[0].0;
        storage.restore_entry(id).unwrap();
        storage.delete_entry(id).unwrap();
        assert_eq!(storage.empty_graveyard(&confirmed).unwrap(), 99);
        assert_eq!(storage.get_deleted_entries(100).unwrap().len(), 2);
    }

    #[test]
    fn changed_cleanup_scope_rolls_back_both_settings_and_deletes() {
        let (_dir, storage) = temp_storage();
        let first = insert_text(&storage, "first");
        let second = insert_text(&storage, "second");
        let settings = Settings {
            retention_max_entries: 1,
            ..Default::default()
        };
        let limits = settings.retention_limits();
        let unsaved = storage
            .preview_retention_with_server_state_at(Utc::now(), &limits, Some(true))
            .unwrap();
        assert_eq!(unsaved.removed_entries, 0);
        assert!(storage
            .apply_preview(&limits, &unsaved.preview_id, None)
            .is_err());
        let preview = storage.preview_retention_at(Utc::now(), &limits).unwrap();
        assert_eq!(preview.removed_entries, 1);
        storage.toggle_star(&first.id).unwrap();
        insert_text(&storage, "third");
        assert!(storage
            .apply_preview(&limits, &preview.preview_id, Some(&settings))
            .is_err());
        assert_eq!(storage.get_settings().retention_max_entries, 0);
        assert!(storage.get_entry(&second.id).unwrap().is_some());
        let new = storage.preview_retention_at(Utc::now(), &limits).unwrap();
        assert_eq!(
            storage
                .apply_preview(&limits, &new.preview_id, Some(&settings))
                .unwrap()
                .removed_entries,
            1
        );
        assert_eq!(storage.get_settings().retention_max_entries, 1);
    }

    #[test]
    fn queued_copy_cannot_bypass_a_later_local_only_marker() {
        let (_dir, storage) = temp_storage();
        let e = insert_text(&storage, "private later");
        assert!(storage.can_push(&e).unwrap());
        let hash = e.resolved_flavors().payload_hash(ContentType::Text, None);
        storage
            .insert_entry_with_local_only(ContentType::Text, &e.flavors, None, &hash, None, true)
            .unwrap();
        assert!(!storage.can_push(&e).unwrap());
    }

    #[test]
    fn reopening_legacy_history_preserves_ids_stars_and_typed_identity() {
        let (dir, db) = temp_storage();
        for (kind, value) in [
            (ContentType::File, "/foo\n/bar"),
            (ContentType::Html, "<i>a</i>"),
            (ContentType::Rtf, "rtf"),
        ] {
            let flavors = ClipboardFlavors::from_legacy(kind, Some(value));
            let old_hash = copywraith_core::content::hash_text(value);
            let row = db
                .insert_entry(kind, &flavors, None, &old_hash, None)
                .unwrap()
                .unwrap();
            db.toggle_star(&row.id).unwrap();
            db.db
                .lock()
                .unwrap()
                .execute("DELETE FROM settings WHERE key = 'typed_payloads_v1'", [])
                .unwrap();
            let upgraded = LocalStorage::new(dir.path()).unwrap();
            let typed = flavors.payload_hash(kind, None);
            assert!(upgraded
                .insert_entry(kind, &flavors, None, &typed, None)
                .unwrap()
                .is_none());
            assert!(upgraded.get_entry(&row.id).unwrap().unwrap().starred);
            assert!(upgraded
                .insert_entry(
                    ContentType::Text,
                    &text_flavors(value),
                    None,
                    &old_hash,
                    None
                )
                .unwrap()
                .is_some());
        }
        assert_eq!(db.get_entries(20, 0, false, None).unwrap().len(), 6);
    }

    #[test]
    fn duplicate_capture_repairs_missing_or_damaged_blob() {
        let (dir, storage) = temp_storage();
        let bytes = b"picture";
        let hash = copywraith_core::content::hash_bytes(bytes);
        let capture = || {
            storage
                .insert_entry(
                    ContentType::Image,
                    &ClipboardFlavors::default(),
                    Some(bytes),
                    &hash,
                    None,
                )
                .unwrap()
        };
        assert!(capture().is_some());
        let path = dir.path().join("blobs").join(&hash);
        for missing in [false, true] {
            if missing {
                std::fs::remove_file(&path).unwrap();
            } else {
                std::fs::write(&path, b"broken!").unwrap();
            }
            assert!(capture().is_none());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn pull_before_push_ack_keeps_the_remote_star_for_a_fresh_copy() {
        let (_dir, storage) = temp_storage();
        let entry = insert_text(&storage, "fresh copy");
        let hash = entry
            .resolved_flavors()
            .payload_hash(ContentType::Text, None);
        storage
            .reconcile_remote_entry_by_content_hash(&hash, Utc::now(), true)
            .unwrap();
        assert!(storage.get_entry(&entry.id).unwrap().unwrap().starred);
        assert!(storage
            .mark_synced_if_unchanged(&entry.id, entry.updated_at)
            .unwrap());
        assert!(storage.get_entry(&entry.id).unwrap().unwrap().starred);
    }

    #[test]
    fn restored_clips_have_time_before_automatic_retention() {
        let (_dir, storage) = temp_storage();
        let entry = insert_text(&storage, "restore");
        let now = Utc::now();
        storage
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET updated_at = ?1",
                [(now - chrono::Duration::days(5)).to_rfc3339()],
            )
            .unwrap();
        storage.delete_entry_at(&entry.id, now).unwrap();
        storage.restore_entry_at(&entry.id, now).unwrap();
        let limits = RetentionLimits {
            max_age_days: 1,
            max_entries: 0,
            max_bytes: 0,
        };
        assert_eq!(
            storage
                .preview_retention_at(now, &limits)
                .unwrap()
                .removed_entries,
            0
        );
        assert_eq!(
            storage
                .preview_retention_at(now + chrono::Duration::days(2), &limits)
                .unwrap()
                .removed_entries,
            1
        );
    }

    #[test]
    fn insert_replaces_a_truncated_blob_left_at_the_final_path() {
        let (dir, storage) = temp_storage();
        let bytes = b"\x89PNG\r\n\x1a\n complete image bytes";
        let hash = copywraith_core::content::hash_bytes(bytes);
        let blob_dir = dir.path().join("blobs");
        let final_path = blob_dir.join(&hash);
        // Simulate a process that died mid-write: the final name exists but
        // holds only a prefix of the payload.
        std::fs::write(&final_path, &bytes[..8]).unwrap();

        let flavors = ClipboardFlavors::default();
        let entry = storage
            .insert_entry(ContentType::Image, &flavors, Some(bytes), &hash, None)
            .unwrap()
            .unwrap();

        assert_eq!(entry.blob_hash.as_deref(), Some(hash.as_str()));
        assert_eq!(
            storage.get_blob(&hash).unwrap().as_deref(),
            Some(&bytes[..])
        );
        let names: Vec<String> = std::fs::read_dir(&blob_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![hash]);
    }

    #[test]
    fn insert_keeps_a_valid_existing_blob_without_leaving_temp_files() {
        let (dir, storage) = temp_storage();
        let bytes = b"same picture stored twice under two rows";
        let hash = copywraith_core::content::hash_bytes(bytes);
        let blob_dir = dir.path().join("blobs");
        let final_path = blob_dir.join(&hash);
        std::fs::write(&final_path, bytes).unwrap();

        let flavors = ClipboardFlavors::default();
        storage
            .insert_entry(ContentType::Image, &flavors, Some(bytes), &hash, None)
            .unwrap()
            .unwrap();

        assert_eq!(
            storage.get_blob(&hash).unwrap().as_deref(),
            Some(&bytes[..])
        );
        let names: Vec<String> = std::fs::read_dir(&blob_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![hash]);
    }

    #[test]
    fn opening_storage_removes_only_stale_blob_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let blob_dir = dir.path().join("blobs");
        std::fs::create_dir_all(&blob_dir).unwrap();
        let stale = blob_dir.join(".tmp-stale");
        let fresh = blob_dir.join(".tmp-fresh");
        let real_blob = blob_dir.join("not-a-temp-file");
        std::fs::write(&stale, b"left by a crashed write").unwrap();
        std::fs::write(&fresh, b"another process is writing").unwrap();
        std::fs::write(&real_blob, b"a real blob").unwrap();

        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&stale)
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() - STALE_BLOB_TEMP_AGE * 2),
        )
        .unwrap();
        drop(file);

        let _storage = LocalStorage::new(dir.path()).unwrap();

        assert!(!stale.exists());
        assert!(fresh.exists());
        assert!(real_blob.exists());
    }

    #[test]
    fn pending_pull_progress_survives_reopening_and_clears_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let pending = PendingPull {
            top_updated_at: "2026-09-05T11:01:39.148659308+00:00".to_string(),
            top_id: "01M1RKPBQ7JNSQ9DWFTYZT8QYZ".to_string(),
            before_updated_at: "2026-09-04T09:00:00+00:00".to_string(),
            before_id: "01M1RKPBQ7JNSQ9DWFTYZT8QYY".to_string(),
        };
        {
            let storage = LocalStorage::new(dir.path()).unwrap();
            assert_eq!(storage.get_pending_pull(), None);
            storage.save_pending_pull(&pending).unwrap();
        }
        let storage = LocalStorage::new(dir.path()).unwrap();
        assert_eq!(storage.get_pending_pull(), Some(pending.clone()));
        storage
            .save_sync_watermark("2026-09-05T11:01:39.148659308+00:00", &pending.top_id)
            .unwrap();

        storage.clear_pending_pull().unwrap();
        assert_eq!(storage.get_pending_pull(), None);
        assert!(
            storage.get_sync_watermark().is_some(),
            "the watermark stays"
        );

        storage.save_pending_pull(&pending).unwrap();
        storage.clear_sync_watermark().unwrap();
        assert_eq!(storage.get_pending_pull(), None);
        assert_eq!(storage.get_sync_watermark(), None);
    }

    #[test]
    fn failed_sync_entries_record_attempts_and_retry_times() {
        let (_dir, storage) = temp_storage();
        let now = ts("2026-09-05T12:00:00Z");
        let first = now + chrono::Duration::minutes(1);
        let entry_json = r#"{"id":"01M1RKPBQ7JNSQ9DWFTYZT8QYZ"}"#;
        let attempts = storage
            .record_failed_sync_entry(
                "01M1RKPBQ7JNSQ9DWFTYZT8QYZ",
                entry_json,
                "HTTP 500",
                now,
                |attempts| {
                    assert_eq!(attempts, 1);
                    first
                },
            )
            .unwrap();
        assert_eq!(attempts, 1);

        let due_before = storage
            .list_failed_sync_entries(Some(now + chrono::Duration::seconds(30)), 10)
            .unwrap();
        assert!(due_before.is_empty());
        let due_at = storage.list_failed_sync_entries(Some(first), 10).unwrap();
        assert_eq!(due_at.len(), 1);
        assert_eq!(due_at[0].attempts, 1);
        assert_eq!(due_at[0].last_error, "HTTP 500");
        assert_eq!(due_at[0].entry_json, entry_json);
        assert_eq!(due_at[0].first_failed_at, now.to_rfc3339());

        let second = now + chrono::Duration::minutes(6);
        let attempts = storage
            .record_failed_sync_entry(
                "01M1RKPBQ7JNSQ9DWFTYZT8QYZ",
                entry_json,
                "HTTP 500 again",
                now,
                |attempts| {
                    assert_eq!(attempts, 2);
                    second
                },
            )
            .unwrap();
        assert_eq!(attempts, 2);
        let all = storage.list_failed_sync_entries(None, 10).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].attempts, 2);
        assert_eq!(all[0].last_error, "HTTP 500 again");
        assert_eq!(all[0].next_attempt_at, second.to_rfc3339());
        assert_eq!(all[0].first_failed_at, now.to_rfc3339());

        storage
            .remove_failed_sync_entry("01M1RKPBQ7JNSQ9DWFTYZT8QYZ")
            .unwrap();
        assert!(storage
            .list_failed_sync_entries(None, 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn failed_sync_entry_list_rejects_new_entries_when_full_but_updates_existing() {
        let (_dir, storage) = temp_storage();
        let now = ts("2026-09-05T12:00:00Z");
        {
            let mut db = storage.db.lock().unwrap();
            let tx = db.transaction().unwrap();
            for index in 0..MAX_FAILED_SYNC_ENTRIES {
                let id = format!("01JQZ0R00000000000000{index:05}");
                tx.execute(
                    "INSERT INTO sync_failed_entries
                        (entry_id, attempts, next_attempt_at, first_failed_at, entry_json, last_error)
                     VALUES (?1, 1, ?2, ?2, '{}', 'old')",
                    params![id, now.to_rfc3339()],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let new_id = "01JQZ0R0000000000000099999";
        let error = storage
            .record_failed_sync_entry(new_id, "{}", "HTTP 500", now, |attempts| {
                now + chrono::Duration::seconds(attempts as i64)
            })
            .unwrap_err();
        assert!(error.to_string().contains("full"), "{error}");
        assert_eq!(
            storage.list_failed_sync_entries(None, 1000).unwrap().len(),
            500
        );

        let existing_id = "01JQZ0R0000000000000000000";
        let attempts = storage
            .record_failed_sync_entry(existing_id, "{}", "HTTP 500", now, |attempts| {
                now + chrono::Duration::seconds(attempts as i64)
            })
            .unwrap();
        assert_eq!(attempts, 2);
        storage.clear_sync_watermark().unwrap();
        assert!(storage
            .list_failed_sync_entries(None, 1000)
            .unwrap()
            .is_empty());
    }
}
