use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use tauri::{Emitter, State};

#[cfg(target_os = "android")]
use tauri::Manager;

use crate::models::{EntryForFrontend, Settings};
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
    let entries = state
        .storage
        .get_entries(
            limit.unwrap_or(50),
            offset.unwrap_or(0),
            starred_only.unwrap_or(false),
            search.as_deref(),
        )
        .map_err(|e| e.to_string())?;

    Ok(entries.into_iter().map(project_entry).collect())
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

    if entry.content_type != ContentType::Image {
        return Ok(None);
    }

    let image_base64 = entry
        .blob_hash
        .as_ref()
        .and_then(|hash| state.storage.get_blob(hash).ok().flatten())
        .map(|data| BASE64.encode(&data));

    Ok(image_base64)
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
                if let Some(files) = flavors.file_list.as_deref() {
                    paste::write_and_paste_files(&app, files, entry.sensitive.into())?;
                }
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

    app.clipboard()
        .write_text(text)
        .map_err(|e| format!("Failed to write to clipboard: {}", e))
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
        use tauri_plugin_clipboard_manager::ClipboardExt;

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
#[cfg(any(target_os = "android", test))]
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
#[cfg(any(target_os = "android", test))]
fn is_bidi_override(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

#[tauri::command]
pub async fn sync_now(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<sync::PullSyncResult, String> {
    let storage = state.storage.clone();
    let sync_client = state.sync_client.clone();
    let configured_endpoint = sync::first_configured_endpoint(&storage);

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
            "Pushing local unsynced entries to the server.",
        ),
    );

    if tokio::time::timeout(
        std::time::Duration::from_secs(35),
        sync_client.sync_unsynced_entries(&storage),
    )
    .await
    .is_err()
    {
        let status = configured_endpoint
            .as_ref()
            .map(|endpoint| {
                sync::SyncEndpointStatus::unreachable_endpoint(
                    endpoint,
                    "Timed out while pushing local unsynced entries.",
                )
            })
            .unwrap_or_else(|| sync::checking_status(&storage, "No configured server endpoint."));
        let _ = app.emit("sync-endpoint-status", &status);
        return Ok(sync::PullSyncResult {
            pulled: 0,
            endpoint_status: status,
        });
    }

    let _ = app.emit(
        "sync-endpoint-status",
        sync::checking_status_for_configured_endpoint(
            configured_endpoint.as_ref(),
            "Pulling remote entries from the server.",
        ),
    );

    let pull_result = tokio::time::timeout(
        std::time::Duration::from_secs(35),
        sync_client.pull_new_entries(&storage),
    )
    .await;

    match pull_result {
        Err(_) => {
            let status = configured_endpoint
                .as_ref()
                .map(|endpoint| {
                    sync::SyncEndpointStatus::unreachable_endpoint(
                        endpoint,
                        "Timed out while pulling remote entries.",
                    )
                })
                .unwrap_or_else(|| {
                    sync::checking_status(&storage, "No configured server endpoint.")
                });
            let _ = app.emit("sync-endpoint-status", &status);
            Ok(sync::PullSyncResult {
                pulled: 0,
                endpoint_status: status,
            })
        }
        Ok(Ok(result)) => {
            let _ = app.emit("sync-endpoint-status", &result.endpoint_status);
            if result.pulled > 0 {
                let _ = app.emit("clipboard-updated", ());
            }
            Ok(result)
        }
        Ok(Err(e)) => {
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
        let settings = state.storage.get_settings();
        let config = copywraith_share_target::ShizukuClipboardConfig {
            server_url_primary: settings.server_url_primary,
            server_url_fallback: settings.server_url_fallback,
            api_key: settings.api_key,
        };

        let status = if enabled {
            app.share_target().start_shizuku_clipboard_listener(config)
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
pub async fn get_settings(state: State<'_, AppState>) -> Result<Settings, String> {
    Ok(state.storage.get_settings())
}

#[tauri::command]
pub async fn update_settings(state: State<'_, AppState>, settings: Settings) -> Result<(), String> {
    let previous = state.storage.get_settings();
    state
        .storage
        .save_settings(&settings)
        .map_err(|e| e.to_string())?;

    // Against a different server the old watermark would hide every entry
    // older than it. Re-walking is safe because ingestion is idempotent.
    //
    // Keep the reset after the save. A pull starting in between may use the
    // old watermark once, but its write-back fails the generation check. With
    // the reset first, a pull in between could re-walk the old server and
    // install its watermark against the new one, with no reset left to clear it.
    if sync::server_endpoints_changed(&previous, &settings) {
        state.sync_client.reset_pull_cursor(&state.storage);
    }

    Ok(())
}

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
        let full_text = projected.full_text.expect("a mask is still shown");
        assert_eq!(full_text, expected);
        // A mask is already bounded, so there is nothing more to fetch — the
        // dialog must not call get_entry_text and expect the real value.
        assert!(!projected.full_text_truncated);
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
}
