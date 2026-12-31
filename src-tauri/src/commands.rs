use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use tauri::{Emitter, Manager, State};

use crate::models::{
    DeletedEntryForFrontend, EntryForFrontend, HistoryExportResult, HistoryImportResult,
    RetentionLimits, RetentionSummary, SettingsForFrontend, SettingsUpdate, StorageUsage,
};
use crate::sync;
use crate::AppState;
use copywraith_core::models::ContentType;

#[cfg(mobile)]
use copywraith_core::models::ClipboardFlavors;

#[cfg(desktop)]
use crate::paste;

/// Characters shown in a list row's one-line preview.
const LIST_PREVIEW_CHARS: usize = 200;

/// Upper bound on the text carried by each list row.
///
/// Only the preview dialog ever reads `full_text`, and it shows one entry at a
/// time. Shipping every entry's complete text with the list means serialising it
/// through the WebView IPC bridge for 100 rows the user will not open — which on
/// mobile is the most expensive part of loading the list. Rows longer than this
/// are truncated and flagged; the dialog fetches the rest via `get_entry_text`.
const LIST_FULL_TEXT_CHARS: usize = 4_000;

/// Upper bound on the text `get_entry_text` will return.
///
/// Generous — this is a deliberate, one-entry-at-a-time request, so the cost is
/// paid once rather than per row. It exists only so that a pathological entry
/// (someone copies a multi-megabyte log) cannot push an unbounded string across
/// the IPC bridge and into a single `<pre>` element, which on mobile is enough
/// to stall the WebView.
const ENTRY_TEXT_CHARS: usize = 500_000;

// The on-demand command exists to give the dialog *more* than the list already
// carries. Inverting these would make the extra round trip pointless, so it is
// a compile error rather than a runtime surprise.
const _: () = assert!(ENTRY_TEXT_CHARS > LIST_FULL_TEXT_CHARS);
// Likewise, a row's dialog text must never be shorter than its own one-line
// preview — that projection would read as backwards.
const _: () = assert!(LIST_FULL_TEXT_CHARS > LIST_PREVIEW_CHARS);

/// Truncate to `max_chars` characters (not bytes), appending an ellipsis.
///
/// Returns `None` when the text already fits.
fn truncate_chars(text: &str, max_chars: usize) -> Option<String> {
    let byte_end = match text.char_indices().nth(max_chars) {
        Some((index, _)) => index,
        None => return None,
    };
    Some(format!("{}...", &text[..byte_end]))
}

/// Build the frontend projection of an entry.
///
/// `ClipboardEntry::resolved_flavors` clones every flavor string and
/// `best_plain_text` runs the HTML/RTF stripper across the whole document, so
/// both are done exactly once here. Computing `preview` and `full_text`
/// separately used to do all of that work twice per row.
fn project_entry(entry: copywraith_core::models::ClipboardEntry) -> EntryForFrontend {
    let plain_text = entry.best_plain_text();

    let (preview, full_text, full_text_truncated) = match plain_text {
        // Sensitive entries are masked before they reach the JS context, and a
        // mask is already bounded, so there is never more to fetch.
        Some(plain) if entry.sensitive => {
            let masked = copywraith_core::content::mask_sensitive(&plain, LIST_PREVIEW_CHARS);
            (masked.clone(), Some(masked), false)
        }
        Some(plain) => {
            let preview =
                truncate_chars(&plain, LIST_PREVIEW_CHARS).unwrap_or_else(|| plain.clone());
            match truncate_chars(&plain, LIST_FULL_TEXT_CHARS) {
                Some(bounded) => (preview, Some(bounded), true),
                None => (preview, Some(plain), false),
            }
        }
        None if entry.sensitive => ("[Sensitive]".to_string(), None, false),
        None => {
            let label = match entry.content_type {
                ContentType::Image => "[Image]",
                ContentType::File => "[File]",
                _ => "[Empty]",
            };
            (label.to_string(), None, false)
        }
    };

    EntryForFrontend {
        id: entry.id,
        content_type: entry.content_type,
        preview,
        full_text,
        full_text_truncated,
        has_image: entry.content_type == ContentType::Image && entry.blob_hash.is_some(),
        starred: entry.starred,
        sensitive: entry.sensitive,
        created_at: entry.created_at.to_rfc3339(),
        updated_at: entry.updated_at.to_rfc3339(),
        source_app: entry.source_app,
        approximate_search: false,
    }
}

#[tauri::command]
pub async fn get_entries(
    state: State<'_, AppState>,
    limit: Option<u32>,
    offset: Option<u32>,
    starred_only: Option<bool>,
    search: Option<String>,
) -> Result<Vec<EntryForFrontend>, String> {
    let result = state
        .storage
        .get_entries_with_search(
            limit.unwrap_or(50),
            offset.unwrap_or(0),
            starred_only.unwrap_or(false),
            search.as_deref(),
        )
        .map_err(|e| e.to_string())?;
    let approximate = result.approximate_search;

    Ok(result
        .entries
        .into_iter()
        .map(|entry| {
            let mut projected = project_entry(entry);
            projected.approximate_search = approximate;
            projected
        })
        .collect())
}

/// Return one entry's complete plain text.
///
/// Used by the preview dialog when the list projection had to truncate. Keeping
/// this on demand is what lets `get_entries` stay small.
#[tauri::command]
pub async fn get_entry_text(
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<String>, String> {
    let entry = state
        .storage
        .get_entry(&id)
        .map_err(|e| e.to_string())?
        .ok_or("Entry not found")?;

    let plain_text = entry.best_plain_text();

    // Sensitive payloads stay masked here too — this command must not become a
    // way around the masking applied to the list.
    Ok(match plain_text {
        Some(plain) if entry.sensitive => Some(copywraith_core::content::mask_sensitive(
            &plain,
            LIST_PREVIEW_CHARS,
        )),
        Some(plain) => Some(truncate_chars(&plain, ENTRY_TEXT_CHARS).unwrap_or(plain)),
        None => None,
    })
}

fn revealable_plain_text(
    entry: &copywraith_core::models::ClipboardEntry,
) -> Result<Option<String>, &'static str> {
    if !entry.sensitive {
        return Err("Entry is not marked sensitive on this device");
    }

    Ok(entry
        .best_plain_text()
        .map(|plain| truncate_chars(&plain, ENTRY_TEXT_CHARS).unwrap_or(plain)))
}

/// Return one sensitive entry's plain text for the open preview only.
///
/// This command exists separately from `get_entry_text` so the normal list and
/// preview path has no accidental way around masking. It is still only a
/// presentation boundary: pasting always reads the stored plaintext locally.
#[tauri::command]
pub async fn reveal_entry_text(
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<String>, String> {
    let entry = state
        .storage
        .get_entry(&id)
        .map_err(|e| e.to_string())?
        .ok_or("Entry not found")?;

    revealable_plain_text(&entry).map_err(str::to_string)
}

#[tauri::command]
pub async fn get_entry_image(
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<String>, String> {
    let entry = state
        .storage
        .get_entry(&id)
        .map_err(|e| e.to_string())?
        .ok_or("Entry not found")?;

    if entry.sensitive || entry.content_type != ContentType::Image {
        return Ok(None);
    }

    let image_base64 = entry
        .blob_hash
        .as_ref()
        .and_then(|hash| state.storage.get_blob(hash).ok().flatten())
        .map(|data| BASE64.encode(&data));

    Ok(image_base64)
}

/// Return a sensitive image for the open preview only.
#[tauri::command]
pub async fn reveal_entry_image(
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<String>, String> {
    let entry = state
        .storage
        .get_entry(&id)
        .map_err(|e| e.to_string())?
        .ok_or("Entry not found")?;

    if !entry.sensitive {
        return Err("Entry is not marked sensitive on this device".to_string());
    }
    if entry.content_type != ContentType::Image {
        return Ok(None);
    }

    Ok(entry
        .blob_hash
        .as_ref()
        .and_then(|hash| state.storage.get_blob(hash).ok().flatten())
        .map(|data| BASE64.encode(&data)))
}

/// Set the device-local sensitivity decision and return the updated projection.
///
/// The answer is not synchronized: the server and every other device keep their
/// own judgement, as do older versions of Copywraith reading the same server.
#[tauri::command]
pub async fn set_entry_sensitive(
    state: State<'_, AppState>,
    id: String,
    sensitive: bool,
) -> Result<EntryForFrontend, String> {
    if !state
        .storage
        .set_sensitive_override(&id, sensitive)
        .map_err(|e| e.to_string())?
    {
        return Err("Entry not found".to_string());
    }

    let entry = state
        .storage
        .get_entry(&id)
        .map_err(|e| e.to_string())?
        .ok_or("Entry not found")?;
    Ok(project_entry(entry))
}

#[tauri::command]
pub async fn toggle_star(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    let starred = state.storage.toggle_star(&id).map_err(|e| e.to_string())?;

    // The toggle left the row unsynced. Waiting for the push here held the
    // star button for a network round trip, and for the connect timeout of
    // every endpoint when the server was unreachable. The sync loop pushes it
    // instead, in order with any further toggles.
    state.sync_client.request_sync();

    Ok(starred)
}

#[tauri::command]
pub async fn delete_entry(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.storage.delete_entry(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn restore_entry(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.storage.restore_entry(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_deleted_entries(
    state: State<'_, AppState>,
    limit: Option<u32>,
) -> Result<Vec<DeletedEntryForFrontend>, String> {
    let entries = state
        .storage
        .get_deleted_entries(limit.unwrap_or(100))
        .map_err(|e| e.to_string())?;
    Ok(entries
        .into_iter()
        .map(|deleted| DeletedEntryForFrontend {
            entry: project_entry(deleted.entry),
            deleted_at: deleted.deleted_at.to_rfc3339(),
        })
        .collect())
}

#[tauri::command]
pub async fn delete_entry_permanently(
    state: State<'_, AppState>,
    id: String,
) -> Result<bool, String> {
    state
        .storage
        .delete_entry_permanently(&id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn empty_graveyard(
    state: State<'_, AppState>,
    confirmed: Vec<(String, String)>,
) -> Result<usize, String> {
    state
        .storage
        .empty_graveyard(&confirmed)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn paste_entry(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let entry = state
        .storage
        .get_entry(&id)
        .map_err(|e| e.to_string())?
        .ok_or("Entry not found")?;

    #[cfg(desktop)]
    {
        match entry.content_type {
            ContentType::Image => {
                if let Some(hash) = &entry.blob_hash {
                    if let Some(data) = state.storage.get_blob(hash).map_err(|e| e.to_string())? {
                        paste::write_and_paste_image(&app, &data, entry.sensitive.into())?;
                    }
                }
            }
            ContentType::File => {
                let flavors = entry.resolved_flavors();
                let Some(files) = flavors.file_list.as_deref() else {
                    return Err("This entry has no files to paste".to_string());
                };
                let files = desktop_paste_file_paths(&state.storage, &entry, files)?;
                paste::write_and_paste_files(&app, &files, entry.sensitive.into())?;
            }
            _ => {
                paste::write_and_paste_flavors(
                    &app,
                    &entry.resolved_flavors(),
                    entry.sensitive.into(),
                )?;
            }
        }
    }

    // On mobile, just write to clipboard (no paste simulation)
    #[cfg(mobile)]
    {
        write_to_clipboard_mobile(&app, &entry, false)?;
    }

    Ok(())
}

/// User-facing error for a relative path with no local blob (for example a
/// Windows path copied on one computer and pasted on another).
const FOREIGN_PASTE_FILE_ERROR: &str = "This file is on another device and can't be pasted here.";

/// File paths to put on the clipboard for a desktop paste.
///
/// Paths copied from a file manager are already absolute local files. A file
/// shared from Android stores only its display name and the bytes in the blob
/// store, so those bytes are copied into the app data folder under a safe file
/// name and the real path is pasted instead of an invalid relative URI.
#[cfg(desktop)]
fn desktop_paste_file_paths(
    storage: &crate::storage::LocalStorage,
    entry: &copywraith_core::models::ClipboardEntry,
    files: &[String],
) -> Result<Vec<String>, String> {
    if files
        .iter()
        .all(|file| std::path::Path::new(file).is_absolute())
    {
        return Ok(files.to_vec());
    }
    let Some(hash) = entry.blob_hash.as_deref() else {
        return Err(FOREIGN_PASTE_FILE_ERROR.to_string());
    };
    if files.len() != 1 {
        return Err("This entry has several files that cannot be pasted together.".to_string());
    }
    let name = safe_paste_file_name(&files[0]);
    let path = storage
        .materialize_paste_file(hash, &name)
        .map_err(|e| e.to_string())?;
    Ok(vec![path.to_string_lossy().into_owned()])
}

/// A single file name safe to write in the paste-files folder on every desktop.
///
/// Rejects path separators and control/bidi characters through
/// `shared_file_display_name`, replaces characters Windows forbids, trims
/// trailing spaces and dots, and prefixes Windows reserved device names
/// (CON, PRN, AUX, NUL, COM1-9, LPT1-9) with an underscore.
#[cfg(any(desktop, test))]
fn safe_paste_file_name(display_name: &str) -> String {
    let name = shared_file_display_name(Some(display_name), std::path::Path::new("shared-file"));
    let mut safe: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while safe.ends_with([' ', '.']) {
        safe.pop();
    }
    if safe.is_empty() {
        safe = "shared-file".to_string();
    }
    if is_windows_reserved_name(&safe) {
        safe.insert(0, '_');
    }
    safe
}

#[cfg(any(desktop, test))]
fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim()
        .to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && (b'1'..=b'9').contains(&bytes[3])
}

#[tauri::command]
pub async fn paste_entry_plaintext(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let entry = state
        .storage
        .get_entry(&id)
        .map_err(|e| e.to_string())?
        .ok_or("Entry not found")?;

    #[cfg(desktop)]
    {
        if let Some(plaintext) = entry.plain_text_for_paste() {
            paste::write_and_paste_text(&app, &plaintext, entry.sensitive.into())?;
        }
    }

    #[cfg(mobile)]
    {
        write_to_clipboard_mobile(&app, &entry, true)?;
    }

    Ok(())
}

/// On mobile, write entry content to the system clipboard.
/// The official clipboard-manager plugin supports plain text on Android.
#[cfg(mobile)]
fn write_to_clipboard_mobile(
    app: &tauri::AppHandle,
    entry: &copywraith_core::models::ClipboardEntry,
    force_plaintext: bool,
) -> Result<(), String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;

    if entry.content_type == ContentType::Image {
        return Err("Copying images is not supported on Android yet".to_string());
    }

    if entry.content_type == ContentType::File && !force_plaintext {
        return Err("Copying files is not supported on Android yet; copy as plaintext to copy the file name".to_string());
    }

    let text = if force_plaintext {
        entry.plain_text_for_paste()
    } else {
        let flavors = entry.resolved_flavors();
        flavors
            .text_plain
            .clone()
            .or_else(|| flavors.best_plain_text())
            .or_else(|| entry.text_content.clone())
    }
    .unwrap_or_default();

    if text.trim().is_empty() {
        return Err("This entry has no text that Android can copy".to_string());
    };

    let written = if entry.sensitive {
        app.clipboard().write_secret(text)
    } else {
        app.clipboard().write_text(text)
    };
    written.map_err(|e| format!("Failed to write to clipboard: {}", e))
}

/// Capture the current system clipboard and save it as a new entry.
/// Called when the mobile app opens or resumes to persist whatever the user
/// last copied in another app.
#[tauri::command]
pub async fn capture_clipboard(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    // On desktop, clipboard monitoring handles this automatically
    #[cfg(desktop)]
    {
        let _ = &app;
        let _ = &state;
        Ok(false)
    }

    #[cfg(mobile)]
    {
        use tauri::Emitter;
        #[cfg(not(target_os = "android"))]
        use tauri_plugin_clipboard_manager::ClipboardExt;

        #[cfg(target_os = "android")]
        let text = {
            use copywraith_share_target::ShareTargetExt;

            let read = app
                .share_target()
                .read_clipboard_text()
                .map_err(|e| format!("Failed to read clipboard: {}", e))?;
            if read.sensitive {
                return Ok(false);
            }
            if let Some(error) = read.error {
                return Err(format!("Failed to read clipboard: {error}"));
            }
            read.text
        };
        #[cfg(not(target_os = "android"))]
        let text = app
            .clipboard()
            .read_text()
            .map_err(|e| format!("Failed to read clipboard: {}", e))?;

        if text.trim().is_empty() {
            return Ok(false);
        }

        let flavors = ClipboardFlavors {
            text_plain: Some(text.clone()),
            ..ClipboardFlavors::default()
        };
        let content_hash = flavors.payload_hash(ContentType::Text, None);
        match state
            .storage
            .insert_entry(ContentType::Text, &flavors, None, &content_hash, None)
        {
            Ok(Some(entry)) => {
                let _ = app.emit("clipboard-updated", ());
                // Trigger background sync for the new entry
                let sync = state.sync_client.clone();
                let storage = state.storage.clone();
                tauri::async_runtime::spawn(async move {
                    sync.sync_entry(&entry, &storage).await;
                });
                Ok(true)
            }
            Ok(None) => Ok(false), // duplicate content
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(any(target_os = "android", test))]
#[derive(Debug, serde::Deserialize)]
struct PendingShareBatch {
    #[serde(default)]
    items: Vec<PendingShareItem>,
    #[serde(default)]
    rejected: Vec<RejectedShareItem>,
}

#[cfg(any(target_os = "android", test))]
#[derive(Debug, serde::Deserialize)]
struct PendingShareItem {
    #[serde(rename = "type")]
    item_type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    stored_path: Option<String>,
    #[serde(default)]
    source_app: Option<String>,
}

#[cfg(any(target_os = "android", test))]
#[derive(Debug, serde::Deserialize)]
struct RejectedShareItem {
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// A shared file the Android plugin could not stage, shown to the user after
/// importing the rest of the batch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RejectedShare {
    pub file_name: String,
    pub reason: String,
}

#[derive(Debug, serde::Serialize)]
pub struct ImportPendingSharesResult {
    pub imported: usize,
    pub skipped: usize,
    pub rejected: Vec<RejectedShare>,
}

#[derive(Debug, serde::Serialize)]
pub struct PendingSharesStatus {
    pub pending: bool,
    pub staged: bool,
}

#[derive(Debug, serde::Serialize)]
pub struct ResetSyncCursorResult {
    pub reset: bool,
}

#[derive(Debug, serde::Serialize)]
pub struct ShizukuClipboardStatus {
    pub state: String,
    pub message: String,
    pub available: bool,
    pub enabled: bool,
    pub listening: bool,
    pub started: Option<bool>,
    pub backend_uid: Option<i32>,
    pub last_clipboard_text_at: Option<i64>,
}

impl From<copywraith_share_target::ShizukuClipboardStatus> for ShizukuClipboardStatus {
    fn from(status: copywraith_share_target::ShizukuClipboardStatus) -> Self {
        Self {
            state: status.state,
            message: status.message,
            available: status.available,
            enabled: status.enabled,
            listening: status.listening,
            started: status.started,
            backend_uid: status.backend_uid,
            last_clipboard_text_at: status.last_clipboard_text_at,
        }
    }
}

/// Import Android share-sheet payloads persisted by the native Activity.
#[tauri::command]
pub async fn import_pending_shares(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<ImportPendingSharesResult, String> {
    #[cfg(not(target_os = "android"))]
    {
        let _ = &app;
        let _ = &state;
        Ok(ImportPendingSharesResult {
            imported: 0,
            skipped: 0,
            rejected: Vec::new(),
        })
    }

    #[cfg(target_os = "android")]
    {
        use copywraith_share_target::ShareTargetExt;

        if let Err(e) = app.share_target().collect_pending_share() {
            log::debug!(
                "No pending Android share collected from Activity intent: {}",
                e
            );
        }

        let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
        let pending_dir = data_dir.join("pending-shares");
        let failed_dir = pending_dir.join("failed");
        std::fs::create_dir_all(&failed_dir).map_err(|e| e.to_string())?;

        // Older versions archived every imported batch here, duplicating
        // clipboard text indefinitely. Successful imports are already durable
        // in local storage, so the legacy archive is safe to remove.
        let legacy_processed_dir = pending_dir.join("processed");
        if let Err(e) = std::fs::remove_dir_all(&legacy_processed_dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    "Failed to remove legacy Android share archive {:?}: {}",
                    legacy_processed_dir,
                    e
                );
            }
        }

        let mut imported = 0usize;
        let mut skipped = 0usize;
        let mut rejected = Vec::new();

        let paths = match pending_share_batch_paths(&pending_dir) {
            Ok(paths) => paths,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ImportPendingSharesResult {
                    imported,
                    skipped,
                    rejected,
                });
            }
            Err(e) => return Err(e.to_string()),
        };

        for path in paths {
            match import_pending_share_file(&app, &state, &path) {
                Ok(result) => {
                    imported += result.imported;
                    skipped += result.skipped;
                    rejected.extend(result.rejected);

                    if result.had_item_error {
                        move_failed_share_batch(&path, &failed_dir);
                    } else if let Err(e) = std::fs::remove_file(&path) {
                        // Leave it pending so cleanup is retried. Re-import is
                        // safe because local storage deduplicates by content hash.
                        log::warn!("Failed to remove imported share batch {:?}: {}", path, e);
                    }
                }
                Err(e) => {
                    skipped += 1;
                    log::warn!("Failed to import pending Android share {:?}: {}", path, e);
                    move_failed_share_batch(&path, &failed_dir);
                }
            }
        }

        if imported > 0 {
            let _ = app.emit("clipboard-updated", ());
        }

        Ok(ImportPendingSharesResult {
            imported,
            skipped,
            rejected,
        })
    }
}

#[tauri::command]
pub async fn has_pending_shares(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<PendingSharesStatus, String> {
    #[cfg(not(target_os = "android"))]
    {
        let _ = &app;
        let _ = &state;
        Ok(PendingSharesStatus {
            pending: false,
            staged: false,
        })
    }

    #[cfg(target_os = "android")]
    {
        use copywraith_share_target::ShareTargetExt;

        let staged = app
            .share_target()
            .collect_pending_share()
            .map(|status| status.staged)
            .unwrap_or_else(|e| {
                log::debug!(
                    "No pending Android share collected from Activity intent: {}",
                    e
                );
                false
            });

        let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
        let pending_dir = data_dir.join("pending-shares");
        let _ = cleanup_expired_failed_shares(
            &pending_dir.join("failed"),
            &pending_dir.join("files"),
            chrono::Utc::now().timestamp_millis(),
        );
        let has_pending_file = std::fs::read_dir(&pending_dir)
            .ok()
            .map(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    let path = entry.path();
                    path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json")
                })
            })
            .unwrap_or(false);

        let _ = &state;
        Ok(PendingSharesStatus {
            pending: staged || has_pending_file,
            staged,
        })
    }
}

/// Share batch files in the order they were staged. Batch names start with
/// the staging timestamp, so sorting by name keeps separate shares in order
/// instead of the filesystem's `read_dir` order.
#[cfg(any(target_os = "android", test))]
fn pending_share_batch_paths(
    pending_dir: &std::path::Path,
) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(pending_dir)? {
        let path = entry?.path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            paths.push(path);
        }
    }
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(paths)
}

#[cfg(any(target_os = "android", test))]
fn parse_pending_share_batch(data: &str) -> anyhow::Result<PendingShareBatch> {
    Ok(serde_json::from_str(data)?)
}

/// Normalise rejected entries from a staged batch before showing them. The
/// names come from the sending app's provider, so they go through the same
/// final-component sanitising as imported file names; unknown reasons fall
/// back to a generic one instead of reaching the UI verbatim.
#[cfg(any(target_os = "android", test))]
fn normalize_rejected_shares(items: &[RejectedShareItem]) -> Vec<RejectedShare> {
    items
        .iter()
        .map(|item| {
            let file_name = shared_file_display_name(
                item.file_name.as_deref(),
                std::path::Path::new("shared-file"),
            );
            let reason = match item.reason.as_deref() {
                Some("too_large") => "too_large",
                Some("unreadable") => "unreadable",
                _ => "unknown",
            };
            RejectedShare {
                file_name,
                reason: reason.to_string(),
            }
        })
        .collect()
}

#[cfg(target_os = "android")]
struct PendingShareImport {
    imported: usize,
    skipped: usize,
    had_item_error: bool,
    rejected: Vec<RejectedShare>,
}

#[cfg(target_os = "android")]
fn import_pending_share_file(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    path: &std::path::Path,
) -> anyhow::Result<PendingShareImport> {
    let data = std::fs::read_to_string(path)?;
    let batch = parse_pending_share_batch(&data)?;
    let mut imported = 0usize;
    let mut skipped = 0usize;
    let mut had_item_error = false;
    let rejected = normalize_rejected_shares(&batch.rejected);

    for item in batch.items {
        match import_pending_share_item(state, &item) {
            Ok(Some(entry)) => {
                imported += 1;
                let _ = app.emit("clipboard-updated", ());
                let sync = state.sync_client.clone();
                let storage = state.storage.clone();
                tauri::async_runtime::spawn(async move {
                    sync.sync_entry(&entry, &storage).await;
                });
            }
            Ok(None) => skipped += 1,
            Err(e) => {
                skipped += 1;
                had_item_error = true;
                log::warn!("Failed to import Android share item from {:?}: {}", path, e);
            }
        }
    }

    Ok(PendingShareImport {
        imported,
        skipped,
        had_item_error,
        rejected,
    })
}

#[cfg(target_os = "android")]
fn move_failed_share_batch(path: &std::path::Path, failed_dir: &std::path::Path) {
    let target = failed_dir.join(
        path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("share.json")),
    );
    if let Err(e) = std::fs::rename(path, &target) {
        log::warn!(
            "Failed to retain Android share batch {:?} at {:?}: {}",
            path,
            target,
            e
        );
    }
}

/// How long a failed share batch and its staged files are kept before the
/// next pending-share check removes them.
#[cfg(any(target_os = "android", test))]
const FAILED_SHARE_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

#[cfg(any(target_os = "android", test))]
#[derive(Debug, serde::Deserialize)]
struct ArchivedShareBatch {
    #[serde(default)]
    items: Vec<ArchivedShareItem>,
    #[serde(default)]
    created_at: Option<i64>,
}

#[cfg(any(target_os = "android", test))]
#[derive(Debug, serde::Deserialize)]
struct ArchivedShareItem {
    #[serde(default)]
    stored_path: Option<String>,
}

#[cfg(any(target_os = "android", test))]
fn file_modified_ms(path: &std::path::Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let elapsed = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(elapsed.as_millis()).ok()
}

/// Remove failed share batches older than a day and the staged files they
/// reference.
///
/// A failed batch used to stay in `pending-shares/failed` with its files
/// (up to 64 MiB each) forever. Only files inside `pending-shares/files` are
/// removed, so a hand-edited or corrupt archive cannot delete anything else.
#[cfg(any(target_os = "android", test))]
fn cleanup_expired_failed_shares(
    failed_dir: &std::path::Path,
    files_dir: &std::path::Path,
    now_ms: i64,
) -> usize {
    let Ok(entries) = std::fs::read_dir(failed_dir) else {
        return 0;
    };
    let canonical_files = std::fs::canonicalize(files_dir).ok();
    let mut removed = 0usize;

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(data) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(batch) = serde_json::from_str::<ArchivedShareBatch>(&data) else {
            continue;
        };
        let Some(archived_at) = batch.created_at.or_else(|| file_modified_ms(&path)) else {
            continue;
        };
        if now_ms.saturating_sub(archived_at) < FAILED_SHARE_RETENTION_MS {
            continue;
        }

        if let Some(canonical_files) = &canonical_files {
            for item in &batch.items {
                let Some(stored_path) = item.stored_path.as_deref() else {
                    continue;
                };
                let Ok(canonical) = std::fs::canonicalize(stored_path) else {
                    continue;
                };
                if !canonical.starts_with(canonical_files) {
                    continue;
                }
                if let Err(e) = std::fs::remove_file(&canonical) {
                    log::warn!(
                        "Failed to remove staged Android share file {:?}: {}",
                        canonical,
                        e
                    );
                }
            }
        }

        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) => log::warn!(
                "Failed to remove old failed Android share batch {:?}: {}",
                path,
                e
            ),
        }
    }

    removed
}

#[cfg(test)]
mod share_cleanup_tests {
    use super::{cleanup_expired_failed_shares, FAILED_SHARE_RETENTION_MS};

    fn now_ms() -> i64 {
        let elapsed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        i64::try_from(elapsed.as_millis()).unwrap()
    }

    #[test]
    fn expired_failed_batches_release_their_staged_files() {
        let dir = tempfile::tempdir().unwrap();
        let failed = dir.path().join("failed");
        let files = dir.path().join("files");
        let outside = dir.path().join("outside.bin");
        std::fs::create_dir_all(&failed).unwrap();
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(&outside, b"keep").unwrap();

        let old_file = files.join("1-old.mov");
        let new_file = files.join("2-new.mov");
        std::fs::write(&old_file, b"old").unwrap();
        std::fs::write(&new_file, b"new").unwrap();
        let now = now_ms();

        let old_batch = failed.join("old.json");
        let old_data = serde_json::json!({
            "items": [
                {"type": "file", "stored_path": old_file.to_string_lossy()},
                {"type": "file", "stored_path": outside.to_string_lossy()}
            ],
            "created_at": now - FAILED_SHARE_RETENTION_MS - 1000
        });
        std::fs::write(&old_batch, serde_json::to_string(&old_data).unwrap()).unwrap();

        let new_batch = failed.join("new.json");
        let new_data = serde_json::json!({
            "items": [{"type": "file", "stored_path": new_file.to_string_lossy()}],
            "created_at": now
        });
        std::fs::write(&new_batch, serde_json::to_string(&new_data).unwrap()).unwrap();

        assert_eq!(cleanup_expired_failed_shares(&failed, &files, now), 1);
        assert!(!old_file.exists());
        assert!(!old_batch.exists());
        assert!(outside.exists());
        assert!(new_file.exists());
        assert!(new_batch.exists());
    }

    #[test]
    fn a_fresh_failed_batch_without_a_timestamp_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let failed = dir.path().join("failed");
        let files = dir.path().join("files");
        std::fs::create_dir_all(&failed).unwrap();
        std::fs::create_dir_all(&files).unwrap();
        let batch = failed.join("fresh.json");
        std::fs::write(&batch, r#"{"items":[]}"#).unwrap();

        assert_eq!(cleanup_expired_failed_shares(&failed, &files, now_ms()), 0);
        assert!(batch.exists());
    }
}

#[cfg(target_os = "android")]
fn import_pending_share_item(
    state: &State<'_, AppState>,
    item: &PendingShareItem,
) -> anyhow::Result<Option<copywraith_core::models::ClipboardEntry>> {
    match item.item_type.as_str() {
        "text" => import_pending_text_share(state, item),
        "file" => import_pending_file_share(state, item),
        other => {
            log::warn!("Skipping unsupported Android share item type: {}", other);
            Ok(None)
        }
    }
}

#[cfg(target_os = "android")]
fn import_pending_text_share(
    state: &State<'_, AppState>,
    item: &PendingShareItem,
) -> anyhow::Result<Option<copywraith_core::models::ClipboardEntry>> {
    let Some(text) = item.text.as_ref().filter(|text| !text.trim().is_empty()) else {
        return Ok(None);
    };
    let flavors = ClipboardFlavors {
        text_plain: Some(text.clone()),
        ..ClipboardFlavors::default()
    };
    let content_hash = flavors.payload_hash(ContentType::Text, None);
    state.storage.insert_entry(
        ContentType::Text,
        &flavors,
        None,
        &content_hash,
        Some(item.source_app.as_deref().unwrap_or("Android share sheet")),
    )
}

#[cfg(target_os = "android")]
fn import_pending_file_share(
    state: &State<'_, AppState>,
    item: &PendingShareItem,
) -> anyhow::Result<Option<copywraith_core::models::ClipboardEntry>> {
    const MAX_SHARED_BLOB_BYTES: u64 = 64 * 1024 * 1024;

    let Some(stored_path) = item.stored_path.as_deref() else {
        return Ok(None);
    };
    let path = std::path::Path::new(stored_path);
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SHARED_BLOB_BYTES {
        let _ = std::fs::remove_file(path);
        return Ok(None);
    }

    let bytes = std::fs::read(path)?;
    if bytes.is_empty() {
        let _ = std::fs::remove_file(path);
        return Ok(None);
    }

    let result = if item
        .mime_type
        .as_deref()
        .is_some_and(|mime| mime.starts_with("image/"))
        || copywraith_core::content::detect_image_format(&bytes).is_some()
    {
        let content_hash = copywraith_core::content::hash_bytes(&bytes);
        state.storage.insert_entry(
            ContentType::Image,
            &ClipboardFlavors::default(),
            Some(&bytes),
            &content_hash,
            Some(item.source_app.as_deref().unwrap_or("Android share sheet")),
        )
    } else {
        let display_name = shared_file_display_name(item.file_name.as_deref(), path);
        let flavors = ClipboardFlavors {
            file_list: Some(vec![display_name]),
            ..ClipboardFlavors::default()
        };
        let blob_hash = copywraith_core::content::hash_bytes(&bytes);
        let content_hash = flavors.payload_hash(ContentType::File, Some(&blob_hash));
        state.storage.insert_entry(
            ContentType::File,
            &flavors,
            Some(&bytes),
            &content_hash,
            Some(item.source_app.as_deref().unwrap_or("Android share sheet")),
        )
    };

    if result.is_ok() {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// The name recorded for a file shared from another Android app.
///
/// `DISPLAY_NAME` comes from the sending app's content provider and becomes the
/// entry's file list, which a desktop paste turns into a `file://` path. Only a
/// final path component is kept, so a hostile name such as
/// `/Users/alice/.ssh/id_rsa` cannot aim a desktop paste at a real file.
#[cfg(any(target_os = "android", desktop, test))]
fn shared_file_display_name(raw: Option<&str>, stored_path: &std::path::Path) -> String {
    raw.and_then(|name| name.rsplit(['/', '\\']).next())
        .map(str::trim)
        .filter(|name| {
            !name.is_empty()
                && *name != "."
                && *name != ".."
                && !name.chars().any(|c| c.is_control() || is_bidi_override(c))
        })
        .map(str::to_string)
        .unwrap_or_else(|| {
            stored_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("shared-file")
                .to_string()
        })
}

/// Bidirectional overrides can make `photo\u{202E}gpj.exe` display as
/// `photoexe.jpg`, disguising a file's real extension.
#[cfg(any(target_os = "android", desktop, test))]
fn is_bidi_override(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    Automatic,
    Manual,
}

#[tauri::command]
pub async fn sync_now(
    mode: SyncMode,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<sync::PullSyncResult, String> {
    let storage = state.storage.clone();
    let sync_client = state.sync_client.clone();
    let configured_endpoint = sync::first_configured_endpoint(&storage);

    // Sync Now retries clips the server refused earlier, so a fixed server
    // limit or a corrected clip is picked up without waiting for a change.
    if matches!(mode, SyncMode::Manual) {
        storage.clear_push_errors().map_err(|e| e.to_string())?;
    }

    let _ = app.emit(
        "sync-endpoint-status",
        sync::checking_status_for_configured_endpoint(
            configured_endpoint.as_ref(),
            "Manual sync check started.",
        ),
    );

    let _ = app.emit(
        "sync-endpoint-status",
        sync::checking_status_for_configured_endpoint(
            configured_endpoint.as_ref(),
            "Pushing local unsynced entries and pulling remote ones.",
        ),
    );

    // Push and pull run side by side: a slow upload must not stop remote
    // entries from being pulled in the same manual sync.
    let push_future = async {
        match tokio::time::timeout(
            std::time::Duration::from_secs(35),
            sync_client.sync_unsynced_entries(&storage),
        )
        .await
        {
            Err(_) => Some("Local entries were still uploading when the push timed out."),
            Ok(sync::PushBatchOutcome::AlreadyRunning) => {
                Some("Local entries are still uploading in the background.")
            }
            Ok(sync::PushBatchOutcome::Ran) => None,
        }
    };
    // No fixed outer deadline for the pull: each request already has a deadline
    // sized to what it transfers and a stall timeout, and a long pull keeps its
    // progress page by page. Cancelling it at a fixed time made a large
    // history impossible to finish. Waiting for a pull already running in the
    // background loop also no longer turns into a timeout.
    let (push_note, pull_result) = tokio::join!(push_future, async {
        match mode {
            SyncMode::Manual => sync_client.pull_new_entries_retrying_all(&storage).await,
            SyncMode::Automatic => sync_client.pull_new_entries(&storage).await,
        }
    });

    match pull_result {
        Ok(mut result) => {
            if let Some(note) = push_note {
                result.endpoint_status.message =
                    Some(match result.endpoint_status.message.take() {
                        Some(existing) => format!("{existing} {note}"),
                        None => note.to_string(),
                    });
            }
            let _ = app.emit("sync-endpoint-status", &result.endpoint_status);
            if result.pulled > 0 {
                let _ = app.emit("clipboard-updated", ());
            }
            Ok(result)
        }
        Err(e) => {
            let fallback_status = configured_endpoint
                .as_ref()
                .map(|endpoint| {
                    sync::SyncEndpointStatus::unreachable_endpoint(endpoint, e.to_string())
                })
                .unwrap_or_else(|| sync::SyncEndpointStatus {
                    state: sync::SyncState::Unreachable,
                    role: None,
                    url: None,
                    message: Some(e.to_string()),
                    checked_at: Some(chrono::Utc::now().to_rfc3339()),
                });
            let _ = app.emit("sync-endpoint-status", &fallback_status);
            Err(e.to_string())
        }
    }
}

#[tauri::command]
pub async fn reset_sync_cursor(
    state: State<'_, AppState>,
) -> Result<ResetSyncCursorResult, String> {
    state.sync_client.reset_pull_cursor(&state.storage);
    Ok(ResetSyncCursorResult { reset: true })
}

#[tauri::command]
pub async fn shizuku_clipboard_status(
    app: tauri::AppHandle,
) -> Result<ShizukuClipboardStatus, String> {
    #[cfg(target_os = "android")]
    {
        use copywraith_share_target::ShareTargetExt;

        app.share_target()
            .shizuku_status()
            .map(Into::into)
            .map_err(|e| e.to_string())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(ShizukuClipboardStatus {
            state: "unavailable".to_string(),
            message: "Shizuku is only available on Android.".to_string(),
            available: false,
            enabled: false,
            listening: false,
            started: None,
            backend_uid: None,
            last_clipboard_text_at: None,
        })
    }
}

/// Android only: opens the native licenses screen, which also lists the
/// Maven libraries. Desktop builds show the bundled notices in the web UI.
#[tauri::command]
pub async fn open_licenses(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        use copywraith_share_target::ShareTargetExt;

        app.share_target()
            .open_licenses()
            .map_err(|e| e.to_string())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Err("The licenses screen is only available on Android.".to_string())
    }
}

#[tauri::command]
pub async fn set_shizuku_clipboard_enabled(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<ShizukuClipboardStatus, String> {
    let mut settings = state.storage.get_settings();
    settings.shizuku_clipboard_enabled = enabled;
    state
        .storage
        .save_settings(&settings)
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "android")]
    {
        use copywraith_share_target::ShareTargetExt;

        let status = if enabled {
            app.share_target().start_shizuku_clipboard_listener()
        } else {
            app.share_target().stop_shizuku_clipboard_listener()
        }
        .map_err(|e| e.to_string())?;
        Ok(status.into())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(ShizukuClipboardStatus {
            state: "unavailable".to_string(),
            message: "Shizuku is only available on Android.".to_string(),
            available: false,
            enabled: false,
            listening: false,
            started: None,
            backend_uid: None,
            last_clipboard_text_at: None,
        })
    }
}

/// Returns the current platform so the frontend can adapt its UI.
/// Returns "android", "ios", "macos", "windows", or "linux".
#[tauri::command]
pub async fn get_platform() -> String {
    #[cfg(target_os = "android")]
    return "android".to_string();
    #[cfg(target_os = "ios")]
    return "ios".to_string();
    #[cfg(target_os = "macos")]
    return "macos".to_string();
    #[cfg(target_os = "windows")]
    return "windows".to_string();
    #[cfg(target_os = "linux")]
    return "linux".to_string();
}

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<SettingsForFrontend, String> {
    let mut settings = SettingsForFrontend::from(&state.storage.get_settings());
    settings.server_url_primary = crate::sync::strip_url_credentials(&settings.server_url_primary);
    settings.server_url_fallback =
        crate::sync::strip_url_credentials(&settings.server_url_fallback);
    Ok(settings)
}

const HISTORY_IMPORT_TEMP_PREFIX: &str = "history-import-";

fn ensure_owner_only_dir(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Remove temporary slice-upload files left by an abandoned or crashed import.
pub fn cleanup_history_import_temp_files(data_dir: &std::path::Path) {
    let imports = data_dir.join("imports");
    let Ok(entries) = std::fs::read_dir(&imports) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(name) = name.to_str() {
            if name.starts_with(HISTORY_IMPORT_TEMP_PREFIX) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn valid_history_import_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 64 && token.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn history_import_path(app: &tauri::AppHandle, token: &str) -> Result<std::path::PathBuf, String> {
    if !valid_history_import_token(token) {
        return Err("Invalid history import token".to_string());
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    Ok(data_dir
        .join("imports")
        .join(format!("{HISTORY_IMPORT_TEMP_PREFIX}{token}.jsonl.tmp")))
}

#[tauri::command]
pub async fn export_history(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    include_sensitive: bool,
) -> Result<HistoryExportResult, String> {
    use std::io::{BufWriter, Write};

    let target_dir = match app.path().download_dir() {
        Ok(dir) => {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            dir
        }
        Err(_) => {
            let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
            let dir = data_dir.join("exports");
            ensure_owner_only_dir(&dir)?;
            dir
        }
    };
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let path = target_dir.join(format!(
        "copywraith-history-{}-{}.jsonl",
        stamp,
        ulid::Ulid::generate()
    ));
    let temp_path = target_dir.join(format!(
        ".copywraith-history-{}.tmp",
        ulid::Ulid::generate()
    ));

    let write_result = (|| -> Result<crate::storage::HistoryExportSummary, String> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&temp_path).map_err(|e| e.to_string())?;
        let mut writer = BufWriter::new(file);
        let summary = state
            .storage
            .export_history_to_writer(&mut writer, include_sensitive)
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        let file = writer.into_inner().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        std::fs::rename(&temp_path, &path).map_err(|e| e.to_string())?;
        Ok(summary)
    })();
    let summary = match write_result {
        Ok(summary) => summary,
        Err(error) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(format!("Could not write the export file: {}", error));
        }
    };

    Ok(HistoryExportResult {
        path: path.to_string_lossy().into_owned(),
        entries: summary.entries,
        blobs: summary.blobs,
        left_out_missing: summary.left_out_missing,
        bytes: summary.bytes,
    })
}

#[tauri::command]
pub async fn begin_history_import(app: tauri::AppHandle) -> Result<String, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    cleanup_history_import_temp_files(&data_dir);
    let imports = data_dir.join("imports");
    ensure_owner_only_dir(&imports)?;
    let token = ulid::Ulid::generate().to_string();
    let path = imports.join(format!("{HISTORY_IMPORT_TEMP_PREFIX}{token}.jsonl.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    Ok(token)
}

#[tauri::command]
pub async fn append_history_import_chunk(
    app: tauri::AppHandle,
    token: String,
    chunk: String,
) -> Result<(), String> {
    use std::io::Write;

    let path = history_import_path(&app, &token)?;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .map_err(|e| format!("Import upload is no longer available: {}", e))?;
    file.write_all(chunk.as_bytes()).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn cancel_history_import(app: tauri::AppHandle, token: String) -> Result<bool, String> {
    let path = history_import_path(&app, &token)?;
    Ok(std::fs::remove_file(path).is_ok())
}

#[tauri::command]
pub async fn import_history(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<HistoryImportResult, String> {
    let path = history_import_path(&app, &token)?;
    if !path.exists() {
        return Err("The uploaded history file is no longer available".to_string());
    }
    let result = state.storage.import_history_file(&path);
    let _ = std::fs::remove_file(&path);
    let result = result.map_err(|e| e.to_string())?;
    if result.imported > 0 {
        state.sync_client.request_sync();
    }
    Ok(result)
}

#[tauri::command]
pub async fn get_storage_usage(state: State<'_, AppState>) -> Result<StorageUsage, String> {
    state.storage.storage_usage().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn preview_retention(
    state: State<'_, AppState>,
    limits: RetentionLimits,
    server_configured: Option<bool>,
) -> Result<RetentionSummary, String> {
    state
        .storage
        .preview_retention_with_server_state_at(chrono::Utc::now(), &limits, server_configured)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn apply_retention(
    preview_id: String,
    state: State<'_, AppState>,
    limits: RetentionLimits,
) -> Result<RetentionSummary, String> {
    state
        .storage
        .apply_preview(&limits, &preview_id, None)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn update_settings(
    #[allow(unused_variables)] app: tauri::AppHandle,
    state: State<'_, AppState>,
    settings: SettingsUpdate,
    preview_id: Option<String>,
) -> Result<crate::models::UpdateSettingsResult, String> {
    let previous = state.storage.get_settings();
    let settings = settings.apply_to(&previous);
    sync::validate_settings_urls(&settings)?;
    let limits = settings.retention_limits();
    if limits.is_disabled() {
        state
            .storage
            .save_settings(&settings)
            .map_err(|e| e.to_string())?;
    } else {
        let preview = preview_id
            .as_deref()
            .ok_or("Preview cleanup before saving history limits.")?;
        state
            .storage
            .apply_preview(&limits, preview, Some(&settings))
            .map_err(|e| e.to_string())?;
    }

    // Against a different server the old watermark would hide every entry
    // older than it. Re-walking is safe because ingestion is idempotent.
    //
    // Keep the reset after the save. A pull starting in between may use the
    // old watermark once, but its write-back fails the generation check. With
    // the reset first, a pull in between could re-walk the old server and
    // install its watermark against the new one, with no reset left to clear it.
    if sync::server_endpoints_changed(&previous, &settings) {
        state.sync_client.reset_pull_cursor(&state.storage);
        if let Err(error) = state.storage.clear_push_errors() {
            log::warn!("Failed to clear refused push errors after server change: {error}");
        }
    }

    // The desktop registers the new shortcuts here, so that one the system
    // refuses can be replaced before this call answers.
    #[cfg(desktop)]
    {
        crate::shortcuts::register_saved(&app, &state.storage, &settings, &previous)
    }

    #[cfg(mobile)]
    {
        Ok(crate::models::UpdateSettingsResult::default())
    }
}

/// Register the saved shortcuts again. `update_settings` already does this
/// after it saves, so this is only needed after the stored Settings changed
/// some other way.
#[tauri::command]
pub async fn reregister_shortcuts(
    #[allow(unused_variables)] app: tauri::AppHandle,
    #[allow(unused_variables)] state: State<'_, AppState>,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let settings = state.storage.get_settings();
        crate::register_shortcuts(&app, &settings);
    }
    Ok(())
}

/// How the global shortcuts are actually bound, so Settings can explain it.
#[tauri::command]
pub async fn get_shortcut_status(
    #[allow(unused_variables)] state: State<'_, AppState>,
) -> Result<crate::models::ShortcutStatus, String> {
    #[cfg(desktop)]
    let status = state
        .shortcut_status
        .lock()
        .map(|status| status.clone())
        .unwrap_or_default();

    #[cfg(mobile)]
    let status = crate::models::ShortcutStatus {
        mechanism: "unsupported".to_string(),
        message: "Global shortcuts are desktop-only.".to_string(),
        commands: Vec::new(),
        bindings: Vec::new(),
    };

    #[cfg(target_os = "linux")]
    let status = crate::linux::shortcuts::current_status(status);

    Ok(status)
}

#[tauri::command]
pub async fn hide_popup(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(desktop)]
    {
        crate::hide_popup_window(&app);
    }

    #[cfg(mobile)]
    {
        let _ = app;
    }

    Ok(())
}

/// Count of clips the server refused as too large and for other reasons.
#[derive(Debug, serde::Serialize)]
pub struct RefusedPushCounts {
    pub too_large: usize,
    pub refused: usize,
}

#[tauri::command]
pub async fn get_refused_push_counts(
    state: State<'_, AppState>,
) -> Result<RefusedPushCounts, String> {
    let (too_large, refused) = state
        .storage
        .push_error_counts()
        .map_err(|e| e.to_string())?;
    Ok(RefusedPushCounts { too_large, refused })
}

/// Event emitted whenever capture is paused or resumed.
const CAPTURE_PAUSE_CHANGED: &str = "capture-pause-changed";

#[tauri::command]
pub async fn get_capture_pause(
    state: State<'_, AppState>,
) -> Result<crate::models::CapturePauseStatus, String> {
    let pause = *state.capture_pause.lock().map_err(|e| e.to_string())?;
    Ok(pause.status_at(chrono::Utc::now()))
}

/// Pause capture for `minutes`, or until resumed when `minutes` is `None`.
#[tauri::command]
pub async fn pause_capture(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    minutes: Option<u32>,
) -> Result<crate::models::CapturePauseStatus, String> {
    use crate::models::CapturePause;

    let pause = match minutes {
        Some(0) => return Err("A pause needs at least one minute".to_string()),
        Some(minutes) => {
            CapturePause::Until(chrono::Utc::now() + chrono::Duration::minutes(minutes.into()))
        }
        None => CapturePause::Indefinite,
    };
    set_capture_pause(&app, &state, pause)
}

#[tauri::command]
pub async fn resume_capture(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::models::CapturePauseStatus, String> {
    set_capture_pause(&app, &state, crate::models::CapturePause::Active)
}

fn set_capture_pause(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    pause: crate::models::CapturePause,
) -> Result<crate::models::CapturePauseStatus, String> {
    *state.capture_pause.lock().map_err(|e| e.to_string())? = pause;
    let status = pause.status_at(chrono::Utc::now());
    let _ = app.emit(CAPTURE_PAUSE_CHANGED, &status);
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_rejected_shares, parse_pending_share_batch, pending_share_batch_paths,
        project_entry, truncate_chars, RejectedShare, LIST_FULL_TEXT_CHARS, LIST_PREVIEW_CHARS,
    };
    use copywraith_core::models::ClipboardEntry;

    fn char_len(text: &str) -> usize {
        text.chars().count()
    }

    #[test]
    fn short_text_is_sent_whole_and_not_flagged_truncated() {
        let projected = project_entry(ClipboardEntry::new_text("a short note".to_string()));

        assert_eq!(projected.preview, "a short note");
        assert_eq!(projected.full_text.as_deref(), Some("a short note"));
        assert!(!projected.full_text_truncated);
    }

    #[test]
    fn long_text_is_bounded_in_both_preview_and_full_text() {
        let long = "x".repeat(LIST_FULL_TEXT_CHARS * 2);
        let projected = project_entry(ClipboardEntry::new_text(long));

        // The preview stays one line's worth, and full_text stays bounded so a
        // 100-row page cannot balloon the IPC payload.
        assert_eq!(char_len(&projected.preview), LIST_PREVIEW_CHARS + 3);
        let full_text = projected.full_text.expect("bounded text is still sent");
        assert_eq!(char_len(&full_text), LIST_FULL_TEXT_CHARS + 3);
        assert!(projected.full_text_truncated);
    }

    #[test]
    fn text_exactly_at_the_bound_is_not_truncated() {
        let exact = "y".repeat(LIST_FULL_TEXT_CHARS);
        let projected = project_entry(ClipboardEntry::new_text(exact.clone()));

        assert_eq!(projected.full_text.as_deref(), Some(exact.as_str()));
        assert!(!projected.full_text_truncated);
    }

    #[test]
    fn truncation_respects_character_boundaries() {
        // Multi-byte characters must not be split; slicing by byte would panic.
        let text = "é".repeat(LIST_FULL_TEXT_CHARS + 50);
        let projected = project_entry(ClipboardEntry::new_text(text));

        let full_text = projected.full_text.expect("bounded text is still sent");
        assert!(full_text.ends_with("..."));
        assert_eq!(char_len(&full_text), LIST_FULL_TEXT_CHARS + 3);
    }

    #[test]
    fn sensitive_entries_are_masked_and_never_marked_truncated() {
        let secret = "sk-".to_string() + &"9".repeat(LIST_FULL_TEXT_CHARS * 2);
        let mut entry = ClipboardEntry::new_text(secret.clone());
        entry.sensitive = true;

        let projected = project_entry(entry);

        // The mask reveals the endpoints, hides the middle with one star per
        // hidden character, and stays bounded by the preview length.
        let expected = format!("sk-9{}9999", "*".repeat(LIST_PREVIEW_CHARS - 8));
        assert_eq!(projected.preview, expected);
        let full_text = projected.full_text.as_ref().expect("a mask is still shown");
        assert_eq!(full_text, &expected);
        assert!(!serde_json::to_string(&projected).unwrap().contains(&secret));
        // A mask is already bounded, so there is nothing more to fetch — the
        // dialog must not call get_entry_text and expect the real value.
        assert!(!projected.full_text_truncated);
    }

    #[test]
    fn revealing_requires_the_effective_sensitive_state() {
        let secret = "password=hunter2".to_string();
        let mut entry = ClipboardEntry::new_text(secret.clone());
        entry.sensitive = true;
        assert_eq!(
            super::revealable_plain_text(&entry).unwrap().as_deref(),
            Some(secret.as_str())
        );

        entry.sensitive = false;
        assert!(super::revealable_plain_text(&entry).is_err());
    }

    #[test]
    fn html_is_stripped_for_the_preview() {
        let projected = project_entry(ClipboardEntry::new_html(
            "<p>Hello <b>world</b></p>".to_string(),
        ));

        assert_eq!(projected.preview, "Hello world");
    }

    #[test]
    fn truncate_chars_returns_none_when_the_text_already_fits() {
        assert_eq!(truncate_chars("short", 100), None);
        assert_eq!(truncate_chars("exact", 5), None);
        assert_eq!(truncate_chars("abcdef", 3).as_deref(), Some("abc..."));
    }

    #[test]
    fn shared_file_names_keep_only_their_final_component() {
        use super::shared_file_display_name;
        let stored = std::path::Path::new("/data/pending-shares/files/1-uuid-report.pdf");

        assert_eq!(
            shared_file_display_name(Some("report.pdf"), stored),
            "report.pdf"
        );
        assert_eq!(
            shared_file_display_name(Some("/Users/alice/.ssh/id_rsa"), stored),
            "id_rsa"
        );
        assert_eq!(
            shared_file_display_name(Some("C:\\Users\\bob\\secret.txt"), stored),
            "secret.txt"
        );
        for unusable in [
            None,
            Some(""),
            Some("   "),
            Some("folder/"),
            Some(".."),
            Some("a/.."),
            Some("report\u{0}.pdf"),
            Some("bad\nname.txt"),
            Some("photo\u{202E}gpj.exe"),
        ] {
            assert_eq!(
                shared_file_display_name(unusable, stored),
                "1-uuid-report.pdf",
                "{unusable:?}"
            );
        }
    }

    #[test]
    fn entries_without_text_get_a_type_label() {
        let projected = project_entry(ClipboardEntry::new_image("a".repeat(64), 12));

        assert_eq!(projected.preview, "[Image]");
        assert!(projected.full_text.is_none());
        assert!(!projected.full_text_truncated);
    }

    #[test]
    fn share_batches_written_before_rejected_entries_still_parse() {
        let batch = parse_pending_share_batch(
            r#"{"items":[{"type":"file","text":"a note","mime_type":"text/plain","file_name":"notes.txt","stored_path":"/data/notes.txt","source_app":"Notes"}],"created_at":123}"#,
        )
        .unwrap();

        assert_eq!(batch.items.len(), 1);
        let item = &batch.items[0];
        assert_eq!(item.item_type, "file");
        assert_eq!(item.text.as_deref(), Some("a note"));
        assert_eq!(item.mime_type.as_deref(), Some("text/plain"));
        assert_eq!(item.file_name.as_deref(), Some("notes.txt"));
        assert_eq!(item.stored_path.as_deref(), Some("/data/notes.txt"));
        assert_eq!(item.source_app.as_deref(), Some("Notes"));
        assert!(batch.rejected.is_empty());
    }

    #[test]
    fn batches_with_rejected_entries_still_read_in_the_previous_batch_shape() {
        // The release before skipped-file reporting only knew `items`; serde
        // ignores unknown fields, so a new batch still imports its items there.
        #[derive(serde::Deserialize)]
        struct PreviousPendingShareBatch {
            #[serde(default)]
            items: Vec<PreviousPendingShareItem>,
        }
        #[derive(serde::Deserialize)]
        struct PreviousPendingShareItem {
            #[serde(rename = "type")]
            item_type: String,
            #[serde(default)]
            text: Option<String>,
        }

        let previous: PreviousPendingShareBatch = serde_json::from_str(
            r#"{"items":[{"type":"text","text":"kept"}],"rejected":[{"file_name":"big.mov","reason":"too_large"}],"created_at":1}"#,
        )
        .unwrap();

        assert_eq!(previous.items.len(), 1);
        assert_eq!(previous.items[0].item_type, "text");
        assert_eq!(previous.items[0].text.as_deref(), Some("kept"));
    }

    #[test]
    fn rejected_share_entries_are_sanitised_and_known_reasons_kept() {
        let batch = parse_pending_share_batch(
            r#"{"items":[],"rejected":[
                {"file_name":"holiday.mp4","reason":"too_large"},
                {"file_name":"/Users/alice/secret/notes.txt","reason":"unreadable"},
                {"file_name":"photo\u202Egpj.exe","reason":"something_new"},
                {"reason":""}
            ]}"#,
        )
        .unwrap();

        assert_eq!(
            normalize_rejected_shares(&batch.rejected),
            vec![
                RejectedShare {
                    file_name: "holiday.mp4".to_string(),
                    reason: "too_large".to_string(),
                },
                RejectedShare {
                    file_name: "notes.txt".to_string(),
                    reason: "unreadable".to_string(),
                },
                RejectedShare {
                    file_name: "shared-file".to_string(),
                    reason: "unknown".to_string(),
                },
                RejectedShare {
                    file_name: "shared-file".to_string(),
                    reason: "unknown".to_string(),
                },
            ]
        );
    }

    #[test]
    fn pending_share_batches_import_in_staged_order() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["200-b.json", "100-a.json", "notes.txt", "300-c.json"] {
            std::fs::write(dir.path().join(name), "{}").unwrap();
        }

        let names: Vec<String> = pending_share_batch_paths(dir.path())
            .unwrap()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();

        assert_eq!(names, vec!["100-a.json", "200-b.json", "300-c.json"]);
    }

    #[cfg(desktop)]
    #[test]
    fn shared_file_entry_is_materialised_under_data_for_desktop_paste() {
        use super::desktop_paste_file_paths;
        use crate::storage::LocalStorage;
        use copywraith_core::content::hash_bytes;
        use copywraith_core::models::{ClipboardFlavors, ContentType};

        let data_dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(data_dir.path()).unwrap();
        let bytes = b"%PDF-1.7 invented shared file";
        let hash = hash_bytes(bytes);
        let flavors = ClipboardFlavors {
            file_list: Some(vec!["report: 2026?.pdf".into()]),
            ..Default::default()
        };
        let content_hash = flavors.payload_hash(ContentType::File, Some(&hash));
        let entry = storage
            .insert_entry(
                ContentType::File,
                &flavors,
                Some(bytes),
                &content_hash,
                Some("Android share sheet"),
            )
            .unwrap()
            .unwrap();

        let paths =
            desktop_paste_file_paths(&storage, &entry, &["report: 2026?.pdf".into()]).unwrap();
        assert_eq!(paths.len(), 1);
        let path = std::path::Path::new(&paths[0]);
        assert!(path.is_absolute());
        assert!(path.starts_with(data_dir.path().join("paste-files").join(&hash)));
        assert_eq!(path.file_name().unwrap(), "report_ 2026_.pdf");
        assert_eq!(std::fs::read(path).unwrap(), bytes);

        let unchanged = desktop_paste_file_paths(
            &storage,
            &entry,
            &["/Users/example/Documents/real.pdf".into()],
        )
        .unwrap();
        assert_eq!(unchanged, ["/Users/example/Documents/real.pdf"]);
    }

    #[test]
    fn safe_paste_file_names_cannot_escape_and_prefix_windows_devices() {
        use super::safe_paste_file_name;

        assert_eq!(
            safe_paste_file_name("../../secret/report.pdf"),
            "report.pdf"
        );
        for (raw, expected) in [
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("PRN.pdf", "_PRN.pdf"),
            ("aux.tar.gz", "_aux.tar.gz"),
            ("NUL", "_NUL"),
            ("COM1", "_COM1"),
            ("com9.log", "_com9.log"),
            ("LPT1.txt", "_LPT1.txt"),
            ("lpt9", "_lpt9"),
            ("COM0.txt", "COM0.txt"),
            ("LPT10.txt", "LPT10.txt"),
            ("report: 2026?.pdf", "report_ 2026_.pdf"),
        ] {
            assert_eq!(safe_paste_file_name(raw), expected, "{raw}");
        }
    }

    #[cfg(desktop)]
    #[test]
    fn a_foreign_path_without_a_blob_says_it_is_on_another_device() {
        use super::{desktop_paste_file_paths, FOREIGN_PASTE_FILE_ERROR};
        use crate::storage::LocalStorage;
        use copywraith_core::models::{ClipboardFlavors, ContentType};

        let data_dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(data_dir.path()).unwrap();
        for files in [
            vec!["C:\\Users\\me\\report.pdf".to_string()],
            vec!["C:\\a.txt".to_string(), "C:\\b.txt".to_string()],
        ] {
            let flavors = ClipboardFlavors {
                file_list: Some(files.clone()),
                ..Default::default()
            };
            let content_hash = flavors.payload_hash(ContentType::File, None);
            let entry = storage
                .insert_entry(ContentType::File, &flavors, None, &content_hash, None)
                .unwrap()
                .unwrap();
            let error = desktop_paste_file_paths(&storage, &entry, &files).unwrap_err();
            assert_eq!(error, FOREIGN_PASTE_FILE_ERROR);
        }
    }

    #[cfg(desktop)]
    #[test]
    fn a_shared_file_entry_with_missing_blob_reports_it() {
        use super::desktop_paste_file_paths;
        use crate::storage::LocalStorage;
        use copywraith_core::content::hash_bytes;
        use copywraith_core::models::{ClipboardFlavors, ContentType};

        let data_dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(data_dir.path()).unwrap();
        let bytes = b"gone";
        let hash = hash_bytes(bytes);
        let flavors = ClipboardFlavors {
            file_list: Some(vec!["gone.txt".into()]),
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
        std::fs::remove_file(data_dir.path().join("blobs").join(&hash)).unwrap();

        let error = desktop_paste_file_paths(&storage, &entry, &["gone.txt".into()]).unwrap_err();
        assert!(error.contains("missing from local storage"), "{error}");
    }
}
