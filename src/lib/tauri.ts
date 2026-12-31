import { addPluginListener, invoke, type PluginListener } from '@tauri-apps/api/core';
import type {
	ClipboardEntry,
	DeletedEntry,
	HistoryExportResult,
	HistoryImportResult,
	RetentionLimits,
	RetentionSummary,
	Settings,
	SettingsUpdate,
	ShortcutStatus,
	StorageUsage,
	UpdateSettingsResult
} from './types';
import type { SyncEndpointStatusInput } from './util/syncStatusStore';
import type { CapturePauseStatus } from './util/capturePause';

export interface SyncNowResult {
	pulled: number;
	endpoint_status: SyncEndpointStatusInput;
}

export interface RefusedPushCounts {
	too_large: number;
	refused: number;
}

export interface RejectedShare {
	file_name: string;
	reason: string;
}

export interface ImportPendingSharesResult {
	imported: number;
	skipped: number;
	rejected?: RejectedShare[];
}

export interface PendingSharesStatus {
	pending: boolean;
	staged: boolean;
}

export interface ShizukuClipboardStatus {
	state: string;
	message: string;
	available: boolean;
	enabled: boolean;
	listening: boolean;
	started?: boolean | null;
	backend_uid?: number | null;
	last_clipboard_text_at?: number | null;
}

export interface ShizukuClipboardStagedEvent {
	captured_at: number;
}

export class TauriService {
	static async getEntries(options?: {
		limit?: number;
		offset?: number;
		starred_only?: boolean;
		search?: string;
	}): Promise<ClipboardEntry[]> {
		return await invoke('get_entries', {
			limit: options?.limit ?? 50,
			offset: options?.offset ?? 0,
			starredOnly: options?.starred_only ?? false,
			search: options?.search ?? null
		});
	}

	static async getCapturePause(): Promise<CapturePauseStatus> {
		return await invoke('get_capture_pause');
	}

	/** Pause capture for `minutes`, or until resumed when `minutes` is null. */
	static async pauseCapture(minutes: number | null): Promise<CapturePauseStatus> {
		return await invoke('pause_capture', { minutes });
	}

	static async resumeCapture(): Promise<CapturePauseStatus> {
		return await invoke('resume_capture');
	}

	static async toggleStar(id: string): Promise<boolean> {
		return await invoke('toggle_star', { id });
	}

	static async deleteEntry(id: string): Promise<boolean> {
		return await invoke('delete_entry', { id });
	}

	static async restoreEntry(id: string): Promise<boolean> {
		return await invoke('restore_entry', { id });
	}

	/** Soft-deleted entries waiting in the 24-hour graveyard. */
	static async getDeletedEntries(limit = 100): Promise<DeletedEntry[]> {
		return await invoke('get_deleted_entries', { limit });
	}

	static async deleteEntryPermanently(id: string): Promise<boolean> {
		return await invoke('delete_entry_permanently', { id });
	}

	static async emptyGraveyard(entries: DeletedEntry[]): Promise<number> {
		const confirmed = entries.map(({ entry, deleted_at }) => [entry.id, deleted_at]);
		return await invoke('empty_graveyard', { confirmed });
	}

	static async getEntryImage(id: string): Promise<string | null> {
		return await invoke('get_entry_image', { id });
	}

	/** Reveal one sensitive image only for an explicit preview action. */
	static async revealEntryImage(id: string): Promise<string | null> {
		return await invoke('reveal_entry_image', { id });
	}

	/** Reveal one sensitive text payload only for an explicit preview action. */
	static async revealEntryText(id: string): Promise<string | null> {
		return await invoke('reveal_entry_text', { id });
	}

	/** Set the device-local sensitivity decision and return the updated entry projection. */
	static async setEntrySensitive(id: string, sensitive: boolean): Promise<ClipboardEntry> {
		return await invoke('set_entry_sensitive', { id, sensitive });
	}

	/**
	 * Fetch one entry's complete plain text.
	 *
	 * The list projection bounds `full_text` so that loading 100 rows does not
	 * push every entry's full contents through the IPC bridge. Call this when a
	 * row reports `full_text_truncated`.
	 */
	static async getEntryText(id: string): Promise<string | null> {
		return await invoke('get_entry_text', { id });
	}

	static async pasteEntry(id: string): Promise<void> {
		await invoke('paste_entry', { id });
	}

	static async pasteEntryPlaintext(id: string): Promise<void> {
		await invoke('paste_entry_plaintext', { id });
	}

	static async getSettings(): Promise<Settings> {
		return await invoke('get_settings');
	}

	static async getStorageUsage(): Promise<StorageUsage> {
		return await invoke('get_storage_usage');
	}

	/**
	 * Save the settings. On the desktop this also registers the shortcuts; the
	 * answer names the ones the system refused, whose earlier keys are kept.
	 */
	static async updateSettings(settings: SettingsUpdate, previewId?: string): Promise<UpdateSettingsResult> {
		const result: UpdateSettingsResult | null = await invoke('update_settings', { settings, previewId });
		return result ?? { kept_shortcuts: [] };
	}

	static async previewRetention(
		limits: RetentionLimits,
		serverConfigured?: boolean
	): Promise<RetentionSummary> {
		return await invoke('preview_retention', {
			limits,
			serverConfigured: serverConfigured ?? null
		});
	}

	static async applyRetention(limits: RetentionLimits, previewId: string): Promise<RetentionSummary> {
		return await invoke('apply_retention', { limits, previewId });
	}

	static async exportHistory(includeSensitive = false): Promise<HistoryExportResult> {
		return await invoke('export_history', { includeSensitive });
	}

	/** Create a temporary owner-only file for a sliced import upload. */
	static async beginHistoryImport(): Promise<string> {
		return await invoke('begin_history_import');
	}

	static async appendHistoryImportChunk(token: string, chunk: string): Promise<void> {
		await invoke('append_history_import_chunk', { token, chunk });
	}

	static async importHistory(token: string): Promise<HistoryImportResult> {
		return await invoke('import_history', { token });
	}

	static async cancelHistoryImport(token: string): Promise<boolean> {
		return await invoke('cancel_history_import', { token });
	}

	/** Register the stored shortcuts again, without saving anything. */
	static async reregisterShortcuts(): Promise<void> {
		await invoke('reregister_shortcuts');
	}

	/** How the global shortcuts are bound — see `ShortcutStatus.mechanism`. */
	static async getShortcutStatus(): Promise<ShortcutStatus> {
		return await invoke('get_shortcut_status');
	}

	/** Read the current system clipboard and save it as a new entry (mobile). */
	static async captureClipboard(): Promise<boolean> {
		return await invoke('capture_clipboard');
	}

	/** Import Android share-sheet payloads staged by the native Activity. */
	static async importPendingShares(): Promise<ImportPendingSharesResult> {
		return await invoke('import_pending_shares');
	}

	/** Check whether Android share-sheet payloads are waiting to import. */
	static async hasPendingShares(): Promise<PendingSharesStatus> {
		return await invoke('has_pending_shares');
	}

	/** Push local changes and pull the latest entries from the server now. */
	static async syncNow(): Promise<SyncNowResult> {
		return await invoke('sync_now', { mode: 'manual' });
	}

	static async refreshSync(): Promise<SyncNowResult> {
		return await invoke('sync_now', { mode: 'automatic' });
	}

	/** Clips the server refused, split into too-large (413) and other refusals. */
	static async getRefusedPushCounts(): Promise<RefusedPushCounts> {
		return await invoke('get_refused_push_counts');
	}

	/** Reset pull cursor so the next sync re-scans server entries. */
	static async resetSyncCursor(): Promise<{ reset: boolean }> {
		return await invoke('reset_sync_cursor');
	}

	/** Get Android Shizuku clipboard listener status. */
	static async shizukuClipboardStatus(): Promise<ShizukuClipboardStatus> {
		return await invoke('shizuku_clipboard_status');
	}

	/** Enable or disable Android Shizuku clipboard listener. */
	static async setShizukuClipboardEnabled(enabled: boolean): Promise<ShizukuClipboardStatus> {
		return await invoke('set_shizuku_clipboard_enabled', { enabled });
	}

	/** Android: open the native open-source licenses screen. */
	static async openLicenses(): Promise<void> {
		await invoke('open_licenses');
	}

	/** Listen for Android Shizuku-staged clipboard entries. */
	static async onShizukuClipboardStaged(
		callback: (event: ShizukuClipboardStagedEvent) => void
	): Promise<PluginListener> {
		return await addPluginListener(
			'copywraith-share-target',
			'shizuku-clipboard-staged',
			callback
		);
	}

	/** Returns the current platform: "android", "ios", "macos", "windows", "linux". */
	static async getPlatform(): Promise<string> {
		return await invoke('get_platform');
	}

	/** Hides the popup window (and NSPanel on macOS when enabled). */
	static async hidePopup(): Promise<void> {
		await invoke('hide_popup');
	}

	/**
	 * Tell the desktop backend that the popup is drawn. The desktop app starts
	 * hidden; a start that wants the popup shows it when it hears this.
	 */
	static async popupReady(): Promise<void> {
		await invoke('popup_ready');
	}
}
