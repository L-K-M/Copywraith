use serde::{Deserialize, Serialize};

use copywraith_core::models::ContentType;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryForFrontend {
    pub id: String,
    pub content_type: ContentType,
    pub preview: String,
    /// Plain text for the preview dialog, bounded so the list stays cheap to
    /// send over IPC. When `full_text_truncated` is set this is only a prefix.
    pub full_text: Option<String>,
    /// True when `full_text` was cut short and the complete text must be
    /// fetched with `get_entry_text`.
    pub full_text_truncated: bool,
    pub has_image: bool,
    pub starred: bool,
    pub sensitive: bool,
    pub created_at: String,
    pub updated_at: String,
    pub source_app: Option<String>,
    /// True when these rows came from the one-edit search fallback rather
    /// than an exact substring match.
    #[serde(default)]
    pub approximate_search: bool,
}

/// Where a local history export was written and what it holds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryExportResult {
    pub path: String,
    pub entries: u32,
    pub blobs: u32,
    pub left_out_missing: u32,
    pub bytes: u64,
}

/// How many clips an import added and how many were already present.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryImportResult {
    pub imported: u32,
    pub skipped: u32,
    pub blobs: u32,
}

/// Local history size and blob problems for the Settings report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageUsage {
    pub total_entries: u32,
    pub text_bytes: u64,
    pub blob_bytes: u64,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub shm_bytes: u64,
    pub missing_blobs: u32,
    pub corrupt_blobs: u32,
    pub orphan_blobs: u32,
    pub orphan_blob_bytes: u64,
}

/// A soft-deleted entry in the local graveyard, with the time it was deleted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedEntryForFrontend {
    pub entry: EntryForFrontend,
    pub deleted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct Settings {
    pub server_url_primary: String,
    pub server_url_fallback: String,
    pub api_key: String,
    pub shortcut_toggle_popup: String,
    pub shortcut_starred_popup: String,
    pub shortcut_paste_plaintext: String,
    #[serde(default)]
    pub shizuku_clipboard_enabled: bool,
    /// Delete unstarred clips last copied more than this many days ago; 0 keeps them forever.
    #[serde(default)]
    pub retention_max_age_days: u32,
    /// Keep at most this many unstarred clips; 0 means no limit.
    #[serde(default)]
    pub retention_max_entries: u32,
    /// Keep unstarred payload bytes at or below this budget; 0 means no limit.
    #[serde(default)]
    pub retention_max_bytes: u64,
}

/// The settings view returned to the popup WebView.
///
/// The stored server password never crosses the IPC bridge. The UI only needs
/// to know whether one is saved so it can leave the field empty and keep it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SettingsForFrontend {
    pub server_url_primary: String,
    pub server_url_fallback: String,
    pub has_api_key: bool,
    pub shortcut_toggle_popup: String,
    pub shortcut_starred_popup: String,
    pub shortcut_paste_plaintext: String,
    pub shizuku_clipboard_enabled: bool,
    pub retention_max_age_days: u32,
    pub retention_max_entries: u32,
    pub retention_max_bytes: u64,
}

impl From<&Settings> for SettingsForFrontend {
    fn from(settings: &Settings) -> Self {
        Self {
            server_url_primary: settings.server_url_primary.clone(),
            server_url_fallback: settings.server_url_fallback.clone(),
            has_api_key: !settings.api_key.is_empty(),
            shortcut_toggle_popup: settings.shortcut_toggle_popup.clone(),
            shortcut_starred_popup: settings.shortcut_starred_popup.clone(),
            shortcut_paste_plaintext: settings.shortcut_paste_plaintext.clone(),
            shizuku_clipboard_enabled: settings.shizuku_clipboard_enabled,
            retention_max_age_days: settings.retention_max_age_days,
            retention_max_entries: settings.retention_max_entries,
            retention_max_bytes: settings.retention_max_bytes,
        }
    }
}

/// Settings updates accepted from the popup WebView.
///
/// `api_key` is omitted to keep the saved password, a string to replace it
/// (empty clears it). Older frontends that send the key still parse.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SettingsUpdate {
    pub server_url_primary: String,
    pub server_url_fallback: String,
    #[serde(default)]
    pub api_key: Option<String>,
    pub shortcut_toggle_popup: String,
    pub shortcut_starred_popup: String,
    pub shortcut_paste_plaintext: String,
    #[serde(default)]
    pub shizuku_clipboard_enabled: bool,
    /// Omitted limits stay as they are.
    #[serde(default)]
    pub retention_max_age_days: Option<u32>,
    #[serde(default)]
    pub retention_max_entries: Option<u32>,
    #[serde(default)]
    pub retention_max_bytes: Option<u64>,
}

impl SettingsUpdate {
    pub fn apply_to(self, existing: &Settings) -> Settings {
        Settings {
            server_url_primary: self.server_url_primary,
            server_url_fallback: self.server_url_fallback,
            api_key: self.api_key.unwrap_or_else(|| existing.api_key.clone()),
            shortcut_toggle_popup: self.shortcut_toggle_popup,
            shortcut_starred_popup: self.shortcut_starred_popup,
            shortcut_paste_plaintext: self.shortcut_paste_plaintext,
            shizuku_clipboard_enabled: self.shizuku_clipboard_enabled,
            retention_max_age_days: self
                .retention_max_age_days
                .unwrap_or(existing.retention_max_age_days),
            retention_max_entries: self
                .retention_max_entries
                .unwrap_or(existing.retention_max_entries),
            retention_max_bytes: self
                .retention_max_bytes
                .unwrap_or(existing.retention_max_bytes),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server_url_primary: String::new(),
            server_url_fallback: String::new(),
            api_key: String::new(),
            shortcut_toggle_popup: "CmdOrCtrl+Shift+V".to_string(),
            shortcut_starred_popup: "CmdOrCtrl+Shift+B".to_string(),
            shortcut_paste_plaintext: "CmdOrCtrl+Shift+Alt+V".to_string(),
            shizuku_clipboard_enabled: false,
            retention_max_age_days: 0,
            retention_max_entries: 0,
            retention_max_bytes: 0,
        }
    }
}

/// Local history retention limits. Zero disables the corresponding limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionLimits {
    pub max_age_days: u32,
    pub max_entries: u32,
    pub max_bytes: u64,
}

impl RetentionLimits {
    pub fn is_disabled(&self) -> bool {
        self.max_age_days == 0 && self.max_entries == 0 && self.max_bytes == 0
    }
}

impl Settings {
    pub fn retention_limits(&self) -> RetentionLimits {
        RetentionLimits {
            max_age_days: self.retention_max_age_days,
            max_entries: self.retention_max_entries,
            max_bytes: self.retention_max_bytes,
        }
    }
}

/// Exact result of a retention preview or cleanup.
///
/// Starred clips are excluded from the candidate set and never counted against
/// a limit, so they are always kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionSummary {
    pub removed_entries: u32,
    pub removed_bytes: u64,
    pub kept_unstarred_entries: u32,
    pub kept_unstarred_bytes: u64,
    pub kept_starred_entries: u32,
    /// Unsynced clips kept locally while a server is configured.
    pub kept_unsynced_entries: u32,
}

/// How Copywraith's global shortcuts are bound, for display in Settings.
///
/// Only Linux has more than one answer here: Wayland forbids in-app key grabs,
/// so the shortcuts are handed to the desktop environment instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShortcutStatus {
    /// `in_process`, `gnome`, `kde`, `kde_connecting`, `kde_unavailable`, `manual`, or `unsupported`.
    pub mechanism: String,
    /// One sentence explaining the mechanism to the user.
    pub message: String,
    /// Commands to bind by hand when native registration is unavailable.
    pub commands: Vec<ShortcutCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShortcutCommand {
    pub label: String,
    pub accelerator: String,
    pub command: String,
}

impl Default for ShortcutStatus {
    fn default() -> Self {
        Self {
            mechanism: "in_process".to_string(),
            message: String::new(),
            commands: Vec::new(),
        }
    }
}

/// Whether clipboard capture is paused ("the ghost sleeps").
///
/// Kept in memory only: a restart always resumes capture, so a forgotten
/// indefinite pause cannot silently stop history for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CapturePause {
    #[default]
    Active,
    Until(chrono::DateTime<chrono::Utc>),
    Indefinite,
}

impl CapturePause {
    pub fn is_paused_at(self, now: chrono::DateTime<chrono::Utc>) -> bool {
        match self {
            CapturePause::Active => false,
            CapturePause::Until(until) => now < until,
            CapturePause::Indefinite => true,
        }
    }

    /// The frontend view at `now`; an expired timed pause reads as active.
    pub fn status_at(self, now: chrono::DateTime<chrono::Utc>) -> CapturePauseStatus {
        match self {
            CapturePause::Until(until) if now < until => CapturePauseStatus {
                paused: true,
                until: Some(until.to_rfc3339()),
            },
            CapturePause::Indefinite => CapturePauseStatus {
                paused: true,
                until: None,
            },
            _ => CapturePauseStatus {
                paused: false,
                until: None,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapturePauseStatus {
    pub paused: bool,
    /// When a timed pause ends (RFC 3339); `None` while paused means until resumed.
    pub until: Option<String>,
}

#[cfg(test)]
mod settings_projection_tests {
    use super::*;

    fn stored(api_key: &str) -> Settings {
        Settings {
            server_url_primary: "http://192.0.2.5:3742".to_string(),
            api_key: api_key.to_string(),
            shortcut_toggle_popup: "CmdOrCtrl+Shift+V".to_string(),
            ..Settings::default()
        }
    }

    #[test]
    fn frontend_settings_never_serialize_the_server_password() {
        let secret = "invented-server-password";
        let projected = SettingsForFrontend::from(&stored(secret));
        let json = serde_json::to_string(&projected).unwrap();
        assert!(!json.contains(secret));
        assert!(projected.has_api_key);
        assert!(!SettingsForFrontend::from(&stored("")).has_api_key);
    }

    #[test]
    fn settings_update_keeps_replaces_or_clears_the_saved_password() {
        let existing = stored("invented-server-password");
        let base = SettingsUpdate {
            server_url_primary: "http://192.0.2.5:3742".to_string(),
            server_url_fallback: String::new(),
            api_key: None,
            shortcut_toggle_popup: "CmdOrCtrl+Shift+V".to_string(),
            shortcut_starred_popup: "CmdOrCtrl+Shift+B".to_string(),
            shortcut_paste_plaintext: "CmdOrCtrl+Shift+Alt+V".to_string(),
            shizuku_clipboard_enabled: false,
            retention_max_age_days: None,
            retention_max_entries: None,
            retention_max_bytes: None,
        };
        let kept = base.clone().apply_to(&existing);
        assert_eq!(kept.api_key, existing.api_key);

        let replaced = SettingsUpdate {
            api_key: Some("replacement-password".to_string()),
            ..base.clone()
        }
        .apply_to(&existing);
        assert_eq!(replaced.api_key, "replacement-password");

        let cleared = SettingsUpdate {
            api_key: Some(String::new()),
            ..base
        }
        .apply_to(&existing);
        assert_eq!(cleared.api_key, "");
        assert!(!SettingsForFrontend::from(&cleared).has_api_key);
    }
}

#[cfg(test)]
mod capture_pause_tests {
    use super::*;

    fn at(value: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    #[test]
    fn a_timed_pause_ends_by_itself() {
        let pause = CapturePause::Until(at("2026-09-25T12:05:00Z"));

        assert!(pause.is_paused_at(at("2026-09-25T12:04:59Z")));
        assert!(!pause.is_paused_at(at("2026-09-25T12:05:00Z")));
        assert_eq!(
            pause.status_at(at("2026-09-25T12:06:00Z")),
            CapturePauseStatus {
                paused: false,
                until: None
            }
        );
        assert_eq!(
            pause.status_at(at("2026-09-25T12:00:00Z")).until.as_deref(),
            Some("2026-09-25T12:05:00+00:00")
        );
    }

    #[test]
    fn an_indefinite_pause_lasts_until_resumed() {
        let now = at("2030-01-01T00:00:00Z");

        assert!(CapturePause::Indefinite.is_paused_at(now));
        assert!(!CapturePause::Active.is_paused_at(now));
        assert_eq!(
            CapturePause::Indefinite.status_at(now),
            CapturePauseStatus {
                paused: true,
                until: None
            }
        );
    }
}
