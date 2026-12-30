use std::path::Path;
use std::sync::Arc;

use copywraith_core::content::hash_bytes;
use copywraith_core::models::{ClipboardFlavors, ContentType};
use tauri::{Emitter, Manager};

use crate::native_clipboard::{ClipboardPayload, NativeClipboard};

use crate::storage::LocalStorage;
use crate::sync::SyncClient;

/// Bounded retry for a clipboard that answers slowly or is briefly locked.
const CAPTURE_RETRY_ATTEMPTS: usize = 2;

const CAPTURE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// Subscribe before starting the native watcher; capture runs on its worker.
pub fn start_monitoring(
    app: tauri::AppHandle,
    storage: Arc<LocalStorage>,
    sync_client: Arc<SyncClient>,
) {
    let callback_app = app.clone();
    let clipboard = app.state::<NativeClipboard>();
    if let Err(error) = clipboard.start_monitor(
        move || {
            let state = callback_app.state::<crate::AppState>();
            // Paused: do not even read the clipboard.
            if state
                .capture_pause
                .lock()
                .is_ok_and(|pause| pause.is_paused_at(chrono::Utc::now()))
            {
                return;
            }
            let clipboard = callback_app.state::<NativeClipboard>();
            handle_clipboard_change(&callback_app, &clipboard, &storage, &sync_client);
        },
        |error| log::error!("Clipboard monitor failed: {error}"),
    ) {
        log::error!("Failed to start clipboard monitor: {error}");
        return;
    }
    log::info!("Clipboard monitor started");
}

/// Handle a clipboard change by reading current clipboard contents and storing them.
///
/// Priority order for primary entry type: Image > File > Text/HTML/RTF bundle,
/// except that non-empty text published beside a rendered image is kept as
/// text unless its HTML is only an `<img>` wrapper (see `read_payload`). Text
/// entries capture all available standard flavors together (`text/plain`,
/// `text/html`, `text/rtf`).
fn handle_clipboard_change(
    app: &tauri::AppHandle,
    clipboard: &NativeClipboard,
    storage: &Arc<LocalStorage>,
    sync_client: &Arc<SyncClient>,
) {
    let source_app = read_cached_source_app(app);

    let mut local_only = false;
    let payload = match read_with_retry(
        || {
            let (payload, marked_local) = clipboard.read_with_local_only()?;
            local_only = marked_local;
            Ok(payload)
        },
        std::thread::sleep,
    ) {
        Ok(payload) => payload,
        Err(error) => {
            log::error!("Failed to capture clipboard: {error}");
            return;
        }
    };
    let flavors = match payload {
        ClipboardPayload::Image(bytes) => {
            let content_hash = hash_bytes(&bytes);
            store_entry(
                app,
                storage,
                sync_client,
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(&bytes),
                &content_hash,
                source_app.as_deref(),
                local_only,
            );
            return;
        }
        ClipboardPayload::Files(files) => {
            if let Some(bytes) = single_image_file(&files) {
                let content_hash = hash_bytes(&bytes);
                store_entry(
                    app,
                    storage,
                    sync_client,
                    ContentType::Image,
                    &ClipboardFlavors::default(),
                    Some(&bytes),
                    &content_hash,
                    source_app.as_deref(),
                    local_only,
                );
                return;
            }
            let flavors = ClipboardFlavors {
                file_list: Some(files),
                ..Default::default()
            };
            let content_hash = flavors.payload_hash(ContentType::File, None);
            store_entry(
                app,
                storage,
                sync_client,
                ContentType::File,
                &flavors,
                None,
                &content_hash,
                source_app.as_deref(),
                local_only,
            );
            return;
        }
        ClipboardPayload::Flavors(flavors) => flavors,
        ClipboardPayload::Private => {
            // Never log the content or its source app: both can identify a secret.
            log::debug!("Skipping clipboard content marked private by its source");
            return;
        }
        ClipboardPayload::OwnWrite => return,
        ClipboardPayload::Empty => {
            log::debug!("Clipboard was empty after retrying");
            return;
        }
    };
    if !flavors.is_empty() {
        let content_type = if flavors.text_plain.is_some() {
            ContentType::Text
        } else if flavors.text_html.is_some() {
            ContentType::Html
        } else {
            ContentType::Rtf
        };

        let content_hash = flavors.payload_hash(content_type, None);
        store_entry(
            app,
            storage,
            sync_client,
            content_type,
            &flavors,
            None,
            &content_hash,
            source_app.as_deref(),
            local_only,
        );
    }
}

/// Read once, and retry when the board is empty or unreadable.
///
/// An X11 owner that is still busy preparing a large copy can time out the
/// first selection request; Windows briefly locks the clipboard while another
/// process writes it. Our own writes and private markers are not retried.
fn read_with_retry(
    mut read: impl FnMut() -> Result<ClipboardPayload, String>,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<ClipboardPayload, String> {
    let mut result = read();
    for _ in 0..CAPTURE_RETRY_ATTEMPTS {
        let retryable = match &result {
            Ok(ClipboardPayload::Empty) | Err(_) => true,
            Ok(_) => false,
        };
        if !retryable {
            return result;
        }
        sleep(CAPTURE_RETRY_DELAY);
        result = read();
    }
    result
}

#[cfg(desktop)]
fn read_cached_source_app(app: &tauri::AppHandle) -> Option<String> {
    let state = app.state::<crate::AppState>();
    state
        .last_focused_app
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

#[cfg(not(desktop))]
fn read_cached_source_app(_app: &tauri::AppHandle) -> Option<String> {
    None
}

/// Store a clipboard entry in local storage and trigger server sync.
#[allow(clippy::too_many_arguments)]
fn store_entry(
    app: &tauri::AppHandle,
    storage: &Arc<LocalStorage>,
    sync_client: &Arc<SyncClient>,
    content_type: ContentType,
    flavors: &ClipboardFlavors,
    blob_content: Option<&[u8]>,
    content_hash: &str,
    source_app: Option<&str>,
    local_only: bool,
) {
    match storage.insert_entry_with_local_only(
        content_type,
        flavors,
        blob_content,
        content_hash,
        source_app,
        local_only,
    ) {
        Ok(Some(entry)) => {
            let _ = app.emit("clipboard-updated", ());
            if !local_only {
                // Trigger background sync
                let sync = sync_client.clone();
                let storage = storage.clone();
                tauri::async_runtime::spawn(async move {
                    sync.sync_entry(&entry, &storage).await;
                });
            }
        }
        Ok(None) => {
            // Duplicate content — still notify frontend of potential reorder
            let _ = app.emit("clipboard-reordered", ());
        }
        Err(e) => {
            log::error!(
                "Failed to store clipboard entry ({:?}): {}",
                content_type,
                e
            );
        }
    }
}

/// The image bytes when exactly one image file was copied.
///
/// Copying one screenshot in a file manager is stored as an image so it can be
/// previewed and pasted as a picture. With several files, converting would keep
/// one image and silently drop the rest of the selection, so the file list is
/// kept instead.
fn single_image_file(files: &[String]) -> Option<Vec<u8>> {
    const MAX_IMAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;

    let [file_path] = files else {
        return None;
    };
    let path = Path::new(file_path);
    if !is_supported_image_path(path) {
        return None;
    }

    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_IMAGE_FILE_BYTES {
        return None;
    }

    let bytes = std::fs::read(path).ok()?;
    copywraith_core::content::detect_image_format(&bytes).map(|_| bytes)
}

fn is_supported_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };

    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
    )
}

#[cfg(test)]
mod tests {
    use super::single_image_file;

    const PNG: &[u8] = include_bytes!("../icons/32x32.png");

    fn file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn one_copied_image_file_becomes_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let image = file(&dir, "shot.png", PNG);

        assert_eq!(single_image_file(&[image]).as_deref(), Some(PNG));
    }

    #[test]
    fn several_copied_files_stay_a_file_list() {
        let dir = tempfile::tempdir().unwrap();
        let report = file(&dir, "report.pdf", b"%PDF-1.7");
        let image = file(&dir, "photo.png", PNG);

        assert_eq!(single_image_file(&[report.clone(), image.clone()]), None);
        assert_eq!(single_image_file(&[image.clone(), image]), None);
        assert_eq!(single_image_file(&[report]), None);
    }

    #[test]
    fn a_file_named_like_an_image_must_contain_one() {
        let dir = tempfile::tempdir().unwrap();
        let fake = file(&dir, "not-really.png", b"plain text");

        assert_eq!(single_image_file(&[fake]), None);
    }

    #[test]
    fn slow_or_locked_clipboard_is_read_again_once_it_answers() {
        use super::{read_with_retry, CAPTURE_RETRY_DELAY};
        use crate::native_clipboard::ClipboardPayload;
        use copywraith_core::models::ClipboardFlavors;

        let mut reads = 0;
        let mut sleeps = 0;
        let result = read_with_retry(
            || {
                reads += 1;
                if reads == 1 {
                    Ok(ClipboardPayload::Empty)
                } else {
                    Ok(ClipboardPayload::Flavors(ClipboardFlavors {
                        text_plain: Some("slow copy".into()),
                        ..Default::default()
                    }))
                }
            },
            |duration| {
                assert_eq!(duration, CAPTURE_RETRY_DELAY);
                sleeps += 1;
            },
        );
        assert!(
            matches!(result, Ok(ClipboardPayload::Flavors(ref flavors)) if flavors.text_plain.as_deref() == Some("slow copy"))
        );
        assert_eq!(reads, 2);
        assert_eq!(sleeps, 1);
    }

    #[test]
    fn own_writes_private_markers_and_content_are_not_retried() {
        use super::{read_with_retry, CAPTURE_RETRY_DELAY};
        use crate::native_clipboard::ClipboardPayload;

        for payload in [
            ClipboardPayload::OwnWrite,
            ClipboardPayload::Private,
            ClipboardPayload::Image(vec![1, 2, 3]),
            ClipboardPayload::Files(vec!["/tmp/a".into()]),
            ClipboardPayload::Empty,
        ] {
            let mut reads = 0;
            let mut sleeps = 0;
            let result = read_with_retry(
                || {
                    reads += 1;
                    Ok(match &payload {
                        ClipboardPayload::OwnWrite => ClipboardPayload::OwnWrite,
                        ClipboardPayload::Private => ClipboardPayload::Private,
                        ClipboardPayload::Image(bytes) => ClipboardPayload::Image(bytes.clone()),
                        ClipboardPayload::Files(files) => ClipboardPayload::Files(files.clone()),
                        _ => ClipboardPayload::Empty,
                    })
                },
                |duration| {
                    assert_eq!(duration, CAPTURE_RETRY_DELAY);
                    sleeps += 1;
                },
            );
            assert!(result.is_ok());
            if matches!(payload, ClipboardPayload::Empty) {
                assert_eq!(reads, 1 + super::CAPTURE_RETRY_ATTEMPTS);
                assert_eq!(sleeps, super::CAPTURE_RETRY_ATTEMPTS);
            } else {
                assert_eq!(reads, 1);
                assert_eq!(sleeps, 0);
            }
        }
    }

    #[test]
    fn capture_errors_retry_a_bound_number_of_times() {
        use super::{read_with_retry, CAPTURE_RETRY_ATTEMPTS, CAPTURE_RETRY_DELAY};

        let mut reads = 0;
        let mut sleeps = 0;
        let result = read_with_retry(
            || {
                reads += 1;
                Err("owner disappeared".to_string())
            },
            |duration| {
                assert_eq!(duration, CAPTURE_RETRY_DELAY);
                sleeps += 1;
            },
        );
        assert!(result.is_err());
        assert_eq!(reads, 1 + CAPTURE_RETRY_ATTEMPTS);
        assert_eq!(sleeps, CAPTURE_RETRY_ATTEMPTS);
    }
}
