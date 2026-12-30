export type ContentType = 'text' | 'html' | 'rtf' | 'image' | 'file';

export interface ClipboardEntry {
	id: string;
	content_type: ContentType;
	preview: string;
	/** Bounded plain text for the preview dialog. A prefix when `full_text_truncated`. */
	full_text: string | null;
	/** True when `full_text` is only a prefix; call `getEntryText` for the rest. */
	full_text_truncated: boolean;
	has_image: boolean;
	image_base64?: string | null;
	starred: boolean;
	sensitive: boolean;
	created_at: string;
	updated_at: string;
	source_app: string | null;
	/** True when the backend matched this row with the typo fallback. */
	approximate_search?: boolean;
}

export interface DeletedEntry {
	entry: ClipboardEntry;
	deleted_at: string;
}

export interface Settings {
	server_url_primary: string;
	server_url_fallback: string;
	has_api_key: boolean;
	shortcut_toggle_popup: string;
	shortcut_starred_popup: string;
	shortcut_paste_plaintext: string;
	shizuku_clipboard_enabled: boolean;
	retention_max_age_days: number;
	retention_max_entries: number;
	retention_max_bytes: number;
}

export interface SettingsUpdate {
	server_url_primary: string;
	server_url_fallback: string;
	/** Omit to keep the saved password, or send a value to replace/clear it. */
	api_key?: string;
	shortcut_toggle_popup: string;
	shortcut_starred_popup: string;
	shortcut_paste_plaintext: string;
	shizuku_clipboard_enabled: boolean;
	retention_max_age_days: number;
	retention_max_entries: number;
	retention_max_bytes: number;
}

export interface RetentionLimits {
	max_age_days: number;
	max_entries: number;
	max_bytes: number;
}

export interface RetentionSummary {
	removed_entries: number;
	removed_bytes: number;
	kept_unstarred_entries: number;
	kept_unstarred_bytes: number;
	kept_starred_entries: number;
	kept_unsynced_entries: number;
}

export interface StorageUsage {
	total_entries: number;
	text_bytes: number;
	blob_bytes: number;
	db_bytes: number;
	wal_bytes: number;
	shm_bytes: number;
	missing_blobs: number;
	corrupt_blobs: number;
	orphan_blobs: number;
	orphan_blob_bytes: number;
}

export interface HistoryExportResult {
	path: string;
	entries: number;
	blobs: number;
	left_out_missing: number;
	bytes: number;
}

export interface HistoryImportResult {
	imported: number;
	skipped: number;
	blobs: number;
}

/** One command a user can bind by hand when the app cannot bind it itself. */
export interface ShortcutCommand {
	label: string;
	accelerator: string;
	command: string;
}

/** How the global shortcuts ended up bound (Linux has more than one answer). */
export interface ShortcutStatus {
	/** `in_process`, `gnome`, `kde`, `kde_connecting`, `kde_unavailable`, `manual`, or `unsupported`. */
	mechanism: string;
	message: string;
	commands: ShortcutCommand[];
}
