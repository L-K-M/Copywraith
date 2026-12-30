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
}

export interface Settings {
	server_url_primary: string;
	server_url_fallback: string;
	api_key: string;
	shortcut_toggle_popup: string;
	shortcut_starred_popup: string;
	shortcut_paste_plaintext: string;
	shizuku_clipboard_enabled: boolean;
}

export interface StorageUsage {
	total_entries: number;
	starred_entries: number;
	sensitive_entries: number;
	text_bytes: number;
	blob_bytes: number;
	blob_files: number;
	db_bytes: number;
	wal_bytes: number;
	shm_bytes: number;
	missing_blobs: number;
	corrupt_blobs: number;
	orphan_blobs: number;
	orphan_blob_bytes: number;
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
