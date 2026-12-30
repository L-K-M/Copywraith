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

/** One command a user can bind by hand when the app cannot bind it itself. */
export interface ShortcutCommand {
	label: string;
	accelerator: string;
	command: string;
}

/** An action a global shortcut can trigger. */
export type ShortcutActionId = 'toggle_popup' | 'starred_popup' | 'paste_plaintext';

/** Why the accelerator Settings holds for an action is not in effect. */
export type ShortcutProblem =
	| { kind: 'invalid' }
	| { kind: 'bare_key' }
	| { kind: 'duplicate_of'; action: ShortcutActionId }
	| { kind: 'refused' };

/** The accelerator Settings holds for one action, and whether it works. */
export interface ShortcutBinding {
	action: ShortcutActionId;
	/** The stored accelerator; empty when the action has no shortcut. */
	accelerator: string;
	problem: ShortcutProblem | null;
}

/** How the global shortcuts ended up bound (Linux has more than one answer). */
export interface ShortcutStatus {
	/** `in_process`, `gnome`, `kde`, `kde_connecting`, `kde_unavailable`, `manual`, or `unsupported`. */
	mechanism: string;
	message: string;
	commands: ShortcutCommand[];
	/** What became of each accelerator Copywraith registered itself. */
	bindings?: ShortcutBinding[];
}

/** A shortcut the system refused; the accelerator that worked before is kept. */
export interface KeptShortcut {
	action: ShortcutActionId;
	refused: string;
	kept: string;
}

/** The answer of `update_settings`. */
export interface UpdateSettingsResult {
	kept_shortcuts: KeptShortcut[];
}
