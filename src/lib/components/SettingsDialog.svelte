<script lang="ts">
	import { Button, Checkbox, ConfirmDialog, MovableDialog } from '@lkmc/system7-ui';
	import LicensesDialog from '#lib/components/LicensesDialog.svelte';
	import GraveyardDialog from '#lib/components/GraveyardDialog.svelte';
	import ShortcutField from './ShortcutField.svelte';
	import { TauriService } from '#lib/tauri.ts';
	import { isMobile, platform } from '#lib/util/platform.ts';
	import { notify } from '#lib/util/notifications.ts';
	import { onMount, tick } from 'svelte';
	import type {
		RetentionLimits,
		RetentionSummary,
		SettingsUpdate,
		ShortcutActionId,
		ShortcutProblem,
		ShortcutStatus,
		StorageUsage
	} from '#lib/types.ts';
	import {
		SHORTCUT_ACTIONS,
		formatAccelerator,
		localShortcutProblem,
		shortcutProblemSentence
	} from '#lib/util/shortcut.ts';
	import { bearerPasswordProblem } from '#lib/util/password.ts';
	import { loadEntries } from '#lib/util/clipboardStore.ts';
	import { validateServerUrl } from '#lib/util/serverUrl.ts';
	import { readBlobInChunks } from '#lib/util/readBlobInChunks.ts';

	let { onclose }: { onclose: () => void } = $props();

	let primaryServerUrl = $state('');
	let fallbackServerUrl = $state('');
	let primaryUrlError = $state('');
	let fallbackUrlError = $state('');
	let apiKey = $state('');
	let savedPrimary = '';
	let savedFallback = '';
	let hasSavedApiKey = $state(false);
	let removeApiKey = $state(false);
	let apiKeyError = $state('');
	let shortcutTogglePopup = $state('CmdOrCtrl+Shift+V');
	let shortcutStarredPopup = $state('CmdOrCtrl+Shift+B');
	let shortcutPastePlaintext = $state('CmdOrCtrl+Shift+Alt+V');
	let shizukuClipboardEnabled = $state(false);
	let shizukuState = $state('unknown');
	let shizukuMessage = $state('Shizuku status has not been checked yet.');
	let shizukuBusy = $state(false);
	let isLoadingSettings = $state(true);
	let isSaving = $state(false);
	let loadError = $state('');
	// How the backend actually bound the shortcuts. Only interesting when it is
	// not the usual in-process grab (i.e. on a Wayland session).
	let shortcutStatus = $state<ShortcutStatus | null>(null);
	// What a save says about a shortcut the system refused, by action.
	let keptAfterRefusal = $state<Partial<Record<ShortcutActionId, string>>>({});
	// Actions whose keys changed since the last registration said something about them.
	let changedSinceRegistration = $state<Partial<Record<ShortcutActionId, boolean>>>({});
	// Said under the fields when a save went through except for some shortcuts.
	let saveNote = $state('');
	let showLicenses = $state(false);
	let showGraveyard = $state(false);
	let storageUsage = $state<StorageUsage | null>(null);
	let storageUsageError = $state('');
	let retentionMaxAgeDays = $state<number | null>(0);
	let retentionMaxEntries = $state<number | null>(0);
	let retentionMaxMb = $state<number | null>(0);
	let retentionPreview = $state<RetentionSummary | null>(null);
	let retentionApplied = $state('');
	let retentionError = $state('');
	let retentionBusy = $state(false);
	let retentionSummaryEl = $state<HTMLDivElement | undefined>();
	type PendingRetention = { kind: 'save' | 'cleanup'; limits: RetentionLimits; previewId: string; count: number };
	let pendingRetention = $state<PendingRetention | null>(null);
	let pendingRetentionMessage = $derived.by(() => {
		const pending = pendingRetention;
		if (!pending) return '';
		const count = pending.count.toLocaleString('en-US');
		return `Remove ${count} clip${pending.count === 1 ? '' : 's'} from this device?`;
	});
	let exportBusy = $state(false);
	let importBusy = $state(false);
	let includeSensitive = $state(false);
	let backupMessage = $state('');
	let backupError = $state('');
	let importInput = $state<HTMLInputElement | undefined>();
	const IMPORT_CHUNK_BYTES = 4 * 1024 * 1024;

	onMount(() => {
		void loadSettings();
	});

	async function loadSettings() {
		isLoadingSettings = true;
		loadError = '';
		try {
			const settings = await TauriService.getSettings();
			savedPrimary = normalizeServerUrl(settings.server_url_primary);
			savedFallback = normalizeServerUrl(settings.server_url_fallback);
			primaryServerUrl = settings.server_url_primary;
			fallbackServerUrl = settings.server_url_fallback;
			apiKey = '';
			hasSavedApiKey = settings.has_api_key;
			removeApiKey = false;
			shortcutTogglePopup = settings.shortcut_toggle_popup;
			shortcutStarredPopup = settings.shortcut_starred_popup;
			shortcutPastePlaintext = settings.shortcut_paste_plaintext;
			shizukuClipboardEnabled = settings.shizuku_clipboard_enabled;
			keptAfterRefusal = {};
			changedSinceRegistration = {};
			saveNote = '';
			retentionMaxAgeDays = settings.retention_max_age_days;
			retentionMaxEntries = settings.retention_max_entries;
			retentionMaxMb = Math.round(settings.retention_max_bytes / (1024 * 1024));
			retentionPreview = null;
			retentionApplied = '';
			retentionError = '';
			void loadStorageUsage();
			if ($isMobile) {
				void refreshShizukuStatus();
			} else {
				void refreshShortcutStatus();
			}
		} catch (e) {
			console.error('Failed to load settings:', e);
			loadError = 'Settings could not be loaded. Existing values have not been changed.';
		} finally {
			isLoadingSettings = false;
		}
	}

	async function handleSave() {
		if (isLoadingSettings || isSaving || loadError) return;
		if (!validateSettingsFields()) return;
		const limits = currentRetentionLimits();
		const limitsDisabled =
			limits.max_age_days === 0 && limits.max_entries === 0 && limits.max_bytes === 0;
		let previewId: string | undefined;
		if (!limitsDisabled) {
			isSaving = true;
			try {
				const preview = await TauriService.previewRetention(limits, serverConfiguredFromFields());
				previewId = preview.preview_id;
				if (preview.removed_entries > 0) {
					pendingRetention = {
						kind: 'save',
						previewId,
						limits,
						count: preview.removed_entries
					};
					return;
				}
			} catch (e) {
				console.error('Failed to preview retention before saving:', e);
				notify('error', `Could not check what saving would remove: ${e}`);
				return;
			} finally {
				isSaving = false;
			}
		}
		await performSave(limits, previewId);
	}

	function validateSettingsFields(): boolean {
		// Validate URLs before saving so misconfiguration surfaces here instead of
		// silently failing later at sync time.
		primaryUrlError = validateServerUrl(primaryServerUrl) ?? '';
		fallbackUrlError = validateServerUrl(fallbackServerUrl) ?? '';
		// Servers never accept a password shorter than eight characters, so a
		// shorter one can only fail later, at sync time. Empty means "not set".
		apiKeyError =
			!removeApiKey && apiKey
				? apiKey.length < 8
					? 'Server passwords have at least 8 characters.'
					: (bearerPasswordProblem(apiKey) ?? '')
				: '';
		if (hasSavedApiKey && !removeApiKey && !apiKey &&
			(savedPrimary !== normalizeServerUrl(primaryServerUrl) ||
			 savedFallback !== normalizeServerUrl(fallbackServerUrl))) {
			apiKeyError = 'Enter the password for the new server or remove the saved password.';
		}
		if (primaryUrlError || fallbackUrlError || apiKeyError || hasShortcutProblem) {
			notify('error', 'Please fix the highlighted fields before saving.');
			return false;
		}
		return true;
	}

	function serverConfiguredFromFields(): boolean {
		return Boolean(
			normalizeServerUrl(primaryServerUrl) || normalizeServerUrl(fallbackServerUrl)
		);
	}

	function buildSettings(limits: RetentionLimits): SettingsUpdate {
		const update: SettingsUpdate = {
			server_url_primary: normalizeServerUrl(primaryServerUrl),
			server_url_fallback: normalizeServerUrl(fallbackServerUrl),
			shortcut_toggle_popup: shortcutTogglePopup,
			shortcut_starred_popup: shortcutStarredPopup,
			shortcut_paste_plaintext: shortcutPastePlaintext,
			shizuku_clipboard_enabled: shizukuClipboardEnabled,
			retention_max_age_days: limits.max_age_days,
			retention_max_entries: limits.max_entries,
			retention_max_bytes: limits.max_bytes
		};
		if (removeApiKey) {
			update.api_key = '';
		} else if (apiKey) {
			update.api_key = apiKey;
		}
		return update;
	}

	async function performSave(limits: RetentionLimits, previewId?: string) {
		isSaving = true;
		try {
			const update = buildSettings(limits);
			const saved = await TauriService.updateSettings(update, previewId);
			savedPrimary = update.server_url_primary;
			savedFallback = update.server_url_fallback;
			if (update.api_key !== undefined) hasSavedApiKey = !!update.api_key;
			apiKey = '';
			removeApiKey = false;
			// Saved. A new server address must take effect now, whatever the
			// shortcuts below do: this dialog may stay open on their account,
			// and after failures the next round is up to two minutes away.
			void TauriService.refreshSync().catch((e) => {
				console.error('Failed to refresh sync status after saving settings:', e);
			});
			void loadEntries();
			if (!$isMobile) {
				// Saving registers the shortcuts. The keys of one the system
				// refused went back to the ones that worked before.
				const refused: Partial<Record<ShortcutActionId, string>> = {};
				for (const kept of saved.kept_shortcuts) {
					setShortcutValue(kept.action, kept.kept);
					refused[kept.action] = sentenceForKeptShortcut(kept.refused, kept.kept);
				}
				keptAfterRefusal = refused;
				changedSinceRegistration = {};
				await refreshShortcutStatus();
				// The dialog stays open so the notes under the fields can be read;
				// a toast would cover its buttons.
				if (saved.kept_shortcuts.length > 0 || SHORTCUT_ACTIONS.some((action) => statusSentence(action.id))) {
					saveNote = 'Saved, but some shortcuts are not in use. The notes under them say why.';
					return;
				}
				// On Wayland the app cannot grab keys itself, so say where the
				// shortcuts actually ended up before the dialog closes.
				if (shortcutStatus && shortcutStatus.mechanism !== 'in_process') {
					notify(
						['gnome', 'kde', 'kde_connecting'].includes(shortcutStatus.mechanism) ? 'info' : 'error',
						shortcutStatus.message,
						6000
					);
				}
			}
			notify('success', 'Settings saved');
			onclose();
		} catch (e) {
			notify('error', `Failed to save settings: ${e}`);
		} finally {
			isSaving = false;
		}
	}

	async function handleConfirmRetention() {
		const pending = pendingRetention;
		pendingRetention = null;
		if (!pending) return;
		if (pending.kind === 'save') {
			await performSave(pending.limits, pending.previewId);
		} else {
			await performCleanup(pending.limits, pending.previewId);
		}
	}

	function handleCancelRetention() {
		pendingRetention = null;
	}

	async function refreshShortcutStatus() {
		try {
			shortcutStatus = await TauriService.getShortcutStatus();
		} catch (e) {
			console.error('Failed to read the global-shortcut status:', e);
			shortcutStatus = null;
		}
	}

	function shortcutValue(action: ShortcutActionId): string {
		switch (action) {
			case 'toggle_popup':
				return shortcutTogglePopup;
			case 'starred_popup':
				return shortcutStarredPopup;
			case 'paste_plaintext':
				return shortcutPastePlaintext;
		}
	}

	function setShortcutValue(action: ShortcutActionId, accelerator: string) {
		switch (action) {
			case 'toggle_popup':
				shortcutTogglePopup = accelerator;
				break;
			case 'starred_popup':
				shortcutStarredPopup = accelerator;
				break;
			case 'paste_plaintext':
				shortcutPastePlaintext = accelerator;
				break;
		}
	}

	function recorded(action: ShortcutActionId, accelerator: string) {
		setShortcutValue(action, accelerator);
		saveNote = '';
		changedSinceRegistration[action] = true;
		delete keptAfterRefusal[action];
	}

	/** What is wrong with the keys in the fields, before they are saved. */
	function fieldProblem(action: ShortcutActionId): ShortcutProblem | null {
		const index = SHORTCUT_ACTIONS.findIndex((candidate) => candidate.id === action);
		const earlier = SHORTCUT_ACTIONS.slice(0, index).map((candidate) => ({
			action: candidate.id,
			accelerator: shortcutValue(candidate.id)
		}));
		return localShortcutProblem(shortcutValue(action), $platform, earlier);
	}

	/** What the last registration says about a stored shortcut. */
	function statusSentence(action: ShortcutActionId): string | undefined {
		const problem = shortcutStatus?.bindings?.find((binding) => binding.action === action)?.problem;
		return problem ? shortcutProblemSentence(problem, $platform) : undefined;
	}

	function sentenceForKeptShortcut(refused: string, kept: string): string {
		const taken = formatAccelerator(refused, $platform);
		if (kept === '') return `${taken} is unavailable, so this shortcut is off.`;
		return `${taken} is unavailable. ${formatAccelerator(kept, $platform)} is kept.`;
	}

	/** The sentence under one field: what is wrong with its keys now, or what the last save said. */
	function shortcutSentence(action: ShortcutActionId): string | undefined {
		const problem = fieldProblem(action);
		if (problem) return shortcutProblemSentence(problem, $platform);
		if (keptAfterRefusal[action]) return keptAfterRefusal[action];
		if (!changedSinceRegistration[action]) return statusSentence(action);
		return undefined;
	}

	let hasShortcutProblem = $derived(
		!$isMobile && SHORTCUT_ACTIONS.some((action) => fieldProblem(action.id) !== null)
	);

	async function refreshShizukuStatus() {
		try {
			const status = await TauriService.shizukuClipboardStatus();
			shizukuState = status.state;
			shizukuMessage = formatShizukuStatus(status);
			shizukuClipboardEnabled = status.enabled || shizukuClipboardEnabled;
		} catch (e) {
			shizukuState = 'unavailable';
			shizukuMessage = `Shizuku status unavailable: ${e}`;
		}
	}

	async function handleToggleShizukuClipboard() {
		if (shizukuBusy) return;
		shizukuBusy = true;
		const nextEnabled = !shizukuClipboardEnabled;
		try {
			const status = await TauriService.setShizukuClipboardEnabled(nextEnabled);
			shizukuClipboardEnabled = status.enabled;
			shizukuState = status.state;
			shizukuMessage = formatShizukuStatus(status);
			if (status.listening) {
				notify('success', 'Shizuku clipboard listener enabled');
			} else if (!nextEnabled) {
				notify('success', 'Shizuku clipboard listener disabled');
			} else {
				notify('info', status.message);
			}
		} catch (e) {
			notify('error', `Failed to update Shizuku listener: ${e}`);
		} finally {
			shizukuBusy = false;
		}
	}

	function formatShizukuStatus(status: Awaited<ReturnType<typeof TauriService.shizukuClipboardStatus>>) {
		const backend =
			status.backend_uid === 0
				? 'root'
				: status.backend_uid === 2000
					? 'ADB shell'
					: status.backend_uid != null
						? `UID ${status.backend_uid}`
						: null;
		return backend ? `${status.message} Backend: ${backend}.` : status.message;
	}

	/** Close the dialog on top of Settings, if there is one (Android's back button). */
	export function closeNestedDialog(): boolean {
		if (pendingRetention) {
			handleCancelRetention();
			return true;
		}
		if (showGraveyard) {
			showGraveyard = false;
			return true;
		}
		return false;
	}

	// Android has a native screen that also lists the Maven libraries; desktop
	// builds show the notices bundled with the frontend.
	async function handleOpenLicenses() {
		if (!$isMobile) {
			showLicenses = true;
			return;
		}
		try {
			await TauriService.openLicenses();
		} catch (e) {
			notify('error', `Failed to open the licenses screen: ${e}`);
		}
	}

	async function handleResetSyncCursor() {
		try {
			await TauriService.resetSyncCursor();
			await TauriService.syncNow();
			notify('success', 'Sync cursor reset. Re-scanning server entries.');
		} catch (e) {
			notify('error', `Failed to reset sync cursor: ${e}`);
		}
	}

	function formatBytes(bytes: number): string {
		if (bytes < 1024) return `${bytes} B`;
		const units = ['KB', 'MB', 'GB'];
		let value = bytes;
		let index = -1;
		do {
			value /= 1024;
			index += 1;
		} while (value >= 1024 && index < units.length - 1);
		return `${value >= 10 ? value.toFixed(0) : value.toFixed(1)} ${units[index]}`;
	}

	function formatPicturesAndFiles(count: number): string {
		if (count === 1) return '1 picture or file';
		return `${count} pictures and files`;
	}

	function leftOutMissingMessage(count: number): string {
		if (count === 1) return '1 clip was left out because its picture is missing.';
		return `${count} clips were left out because their picture is missing.`;
	}

	async function handleExportHistory() {
		if (exportBusy || importBusy) return;
		exportBusy = true;
		backupError = '';
		backupMessage = '';
		try {
			const result = await TauriService.exportHistory(includeSensitive);
			const leftOut =
				result.left_out_missing > 0 ? ` ${leftOutMissingMessage(result.left_out_missing)}` : '';
			backupMessage = `Exported ${result.entries} clip${result.entries === 1 ? '' : 's'} and ${formatPicturesAndFiles(result.blobs)} (${formatBytes(result.bytes)}) to ${result.path}${includeSensitive ? '' : ' Sensitive clips were left out.'}${leftOut}`;
		} catch (e) {
			console.error('Failed to export history:', e);
			backupError = `History export failed: ${e}`;
		} finally {
			exportBusy = false;
		}
	}

	function triggerImport() {
		if (exportBusy || importBusy) return;
		importInput?.click();
	}

	async function handleImportHistoryFile(event: Event) {
		const input = event.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		input.value = '';
		if (!file || exportBusy || importBusy) return;
		importBusy = true;
		backupError = '';
		backupMessage = '';
		let token: string | null = null;
		try {
			const activeToken = await TauriService.beginHistoryImport();
			token = activeToken;
			await readBlobInChunks(file, IMPORT_CHUNK_BYTES, async (chunk) => {
				await TauriService.appendHistoryImportChunk(activeToken, chunk);
			});
			const result = await TauriService.importHistory(activeToken);
			token = null;
			await loadEntries();
			backupMessage = `Imported ${result.imported} clip${result.imported === 1 ? '' : 's'} (${result.skipped} already present, ${formatPicturesAndFiles(result.blobs)} verified).`;
			// An import is never pushed, so say where the clips are now.
			if (result.imported > 0 && (primaryServerUrl.trim() || fallbackServerUrl.trim())) {
				backupMessage += ' They stay on this device until you change a star. Clips marked local only stay here even then.';
			}
		} catch (e) {
			console.error('Failed to import history:', e);
			backupError = `History import failed: ${e}`;
		} finally {
			if (token) {
				try {
					await TauriService.cancelHistoryImport(token);
				} catch {
					// The backend removes the temporary file when import runs.
				}
			}
			importBusy = false;
		}
	}

	function normalizeServerUrl(url: string) {
		return url.trim().replace(/\/+$/, '');
	}

	function currentRetentionLimits(): RetentionLimits {
		const days = Math.max(0, Math.floor(retentionMaxAgeDays ?? 0));
		const entries = Math.max(0, Math.floor(retentionMaxEntries ?? 0));
		const mb = Math.max(0, retentionMaxMb ?? 0);
		return {
			max_age_days: days,
			max_entries: entries,
			max_bytes: Math.round(mb * 1024 * 1024)
		};
	}

	function clearRetentionPreview() {
		retentionPreview = null;
		retentionApplied = '';
		retentionError = '';
	}

	async function loadStorageUsage() {
		storageUsageError = '';
		try {
			storageUsage = await TauriService.getStorageUsage();
		} catch (e) {
			console.error('Failed to read storage usage:', e);
			storageUsageError = 'Storage use could not be read.';
		}
	}

	function formatCount(count: number): string {
		return count.toLocaleString('en-US');
	}

	function blobProblemText(count: number, message: string): string {
		return `${formatCount(count)} picture${count === 1 ? ' or file is' : 's or files are'} ${message}`;
	}

	function formatRetentionPreview(summary: RetentionSummary, limits: RetentionLimits): string {
		if (limits.max_age_days === 0 && limits.max_entries === 0 && limits.max_bytes === 0) {
			return `No limits set. ${summary.kept_starred_entries} starred clips stay and nothing is removed automatically.`;
		}
		const removed =
			summary.removed_entries === 0
				? 'Nothing would be removed right now.'
				: `Would remove ${summary.removed_entries} unstarred clip${summary.removed_entries === 1 ? '' : 's'} (${formatBytes(summary.removed_bytes)}).`;
		const unsynced =
			summary.kept_unsynced_entries > 0
				? ` ${summary.kept_unsynced_entries} clip${summary.kept_unsynced_entries === 1 ? ' is' : 's are'} kept because ${summary.kept_unsynced_entries === 1 ? "it hasn't" : "they haven't"} been synced yet.`
				: '';
		return `${removed} ${summary.kept_starred_entries} starred clip${summary.kept_starred_entries === 1 ? ' stays' : 's stay'} and ${summary.kept_unstarred_entries} unstarred clip${summary.kept_unstarred_entries === 1 ? ' remains' : 's remain'} (${formatBytes(summary.kept_unstarred_bytes)}).${unsynced}${retentionApplied ? ` ${retentionApplied}` : ''}`;
	}

	async function handlePreviewRetention() {
		if (retentionBusy) return;
		retentionBusy = true;
		retentionError = '';
		retentionApplied = '';
		try {
			retentionPreview = await TauriService.previewRetention(currentRetentionLimits());
			await tick();
			retentionSummaryEl?.scrollIntoView({ block: 'nearest' });
		} catch (e) {
			console.error('Failed to preview retention:', e);
			retentionError = 'The cleanup preview could not be loaded.';
		} finally {
			retentionBusy = false;
		}
	}

	async function handleApplyRetention() {
		if (retentionBusy || !retentionPreview) return;
		const limits = currentRetentionLimits();
		if (retentionPreview.removed_entries > 0) {
			pendingRetention = {
				kind: 'cleanup',
				previewId: retentionPreview.preview_id,
				limits,
				count: retentionPreview.removed_entries
			};
			return;
		}
		await performCleanup(limits, retentionPreview.preview_id);
	}

	async function performCleanup(limits: RetentionLimits, previewId: string) {
		if (retentionBusy) return;
		retentionBusy = true;
		retentionError = '';
		retentionApplied = '';
		try {
			const summary = await TauriService.applyRetention(limits, previewId);
			retentionPreview = await TauriService.previewRetention(limits);
			retentionApplied =
				summary.removed_entries === 0
					? 'Nothing was removed.'
					: `Removed ${summary.removed_entries} clip${summary.removed_entries === 1 ? '' : 's'} (${formatBytes(summary.removed_bytes)}).`;
			await loadEntries();
			await tick();
			retentionSummaryEl?.scrollIntoView({ block: 'nearest' });
		} catch (e) {
			console.error('Failed to apply retention:', e);
			retentionError = 'The cleanup could not be completed.';
		} finally {
			retentionBusy = false;
		}
	}
</script>

{#snippet settingsForm()}
	<div class="settings-form" class:mobile={$isMobile}>
		<div class="s7-form-group">
			<label for="primary-server-url">Local Server URL</label>
			<input
				id="primary-server-url"
				type="url"
				class="s7-input"
				placeholder="http://192.168.1.5:3742"
				bind:value={primaryServerUrl}
				aria-invalid={primaryUrlError ? 'true' : undefined}
				oninput={() => (primaryUrlError = '')}
			/>
			{#if primaryUrlError}
				<div class="field-error" role="alert">{primaryUrlError}</div>
			{/if}
			<div class="field-hint">Used first. This can be your local Wi-Fi address.</div>
		</div>

		<div class="s7-form-group">
			<label for="fallback-server-url">VPN Server URL</label>
			<input
				id="fallback-server-url"
				type="url"
				class="s7-input"
				placeholder="http://100.64.0.10:3742"
				bind:value={fallbackServerUrl}
				aria-invalid={fallbackUrlError ? 'true' : undefined}
				oninput={() => (fallbackUrlError = '')}
			/>
			{#if fallbackUrlError}
				<div class="field-error" role="alert">{fallbackUrlError}</div>
			{/if}
			<div class="field-hint">
				Used when the local server cannot be reached. This can be your Tailscale/VPN address.
			</div>
		</div>

		<div class="s7-form-group">
			<label for="server-password">Server Password</label>
			<input
				id="server-password"
				type="password"
				class="s7-input"
				placeholder={hasSavedApiKey ? 'Saved' : 'Password from admin UI'}
				bind:value={apiKey}
				disabled={removeApiKey}
				aria-invalid={apiKeyError ? 'true' : undefined}
				oninput={() => (apiKeyError = '')}
			/>
			{#if hasSavedApiKey}
				<label class="remove-password">
					<input
						type="checkbox"
						bind:checked={removeApiKey}
						onchange={() => {
							if (removeApiKey) {
								apiKey = '';
								apiKeyError = '';
							}
						}}
					/>
					Remove saved password
				</label>
			{/if}
			{#if apiKeyError}
				<div class="field-error" role="alert">{apiKeyError}</div>
			{/if}
			<div class="field-hint">
				{#if hasSavedApiKey}
					Leave this empty to keep the saved password.
				{:else}
					Use the same password configured on the server admin UI. Copywraith sends it as an
					Authorization: Bearer header.
				{/if}
			</div>
		</div>

		{#if $isMobile}
			<div class="section-divider"></div>
			<div class="section-label">Advanced Android Clipboard</div>
			<div class="field-hint">
				Optional Shizuku/Sui integration can listen for Android clipboard changes through a
				privileged helper. If Shizuku is missing, stopped, or permission is denied, Copywraith
				falls back to normal foreground capture and share-sheet import.
			</div>
			<div class="shizuku-status" class:listening={shizukuState === 'listening'}>
				{shizukuMessage}
			</div>
			<div class="settings-actions inline-actions">
				<Button onclick={handleToggleShizukuClipboard} disabled={shizukuBusy}>
					{shizukuClipboardEnabled ? 'Disable Shizuku Listener' : 'Enable Shizuku Listener'}
				</Button>
				<Button onclick={refreshShizukuStatus}>Check Status</Button>
			</div>

			<div class="section-divider"></div>
			<div class="section-label">Mobile Sync Repair</div>
			<div class="field-hint">
				If the Android list differs from the web UI, reset the pull cursor to re-scan server
				entries without deleting local data.
			</div>
			<Button onclick={handleResetSyncCursor}>Reset Sync Cursor</Button>
		{/if}

		{#if !$isMobile}
			<div class="section-divider"></div>
			<div class="section-label">Keyboard Shortcuts</div>

			{#if shortcutStatus?.mechanism.startsWith('kde')}
				<div class="shortcut-hint">
					{#if shortcutStatus.mechanism === 'kde_unavailable'}
						KDE shortcuts are unavailable. Use the commands below and check the status for recovery steps.
					{:else}
						KDE manages these shortcuts. Assign or disable them in System Settings.
					{/if}
					<button class="s7-button" type="button" onclick={refreshShortcutStatus}>Refresh status</button>
				</div>
			{:else}
				<div class="shortcut-fields">
					<ShortcutField
						id="shortcut-toggle"
						label="Toggle Popup"
						value={shortcutTogglePopup}
						problem={shortcutSentence('toggle_popup')}
						hintId="shortcut-hint"
						onrecord={(accelerator) => recorded('toggle_popup', accelerator)}
					/>
					<ShortcutField
						id="shortcut-starred"
						label="Starred Popup"
						value={shortcutStarredPopup}
						problem={shortcutSentence('starred_popup')}
						hintId="shortcut-hint"
						onrecord={(accelerator) => recorded('starred_popup', accelerator)}
					/>
					<ShortcutField
						id="shortcut-plaintext"
						label="Paste as Plaintext"
						value={shortcutPastePlaintext}
						problem={shortcutSentence('paste_plaintext')}
						hintId="shortcut-hint"
						onrecord={(accelerator) => recorded('paste_plaintext', accelerator)}
					/>
				</div>
				<div class="shortcut-hint" id="shortcut-hint">
					{#if saveNote}
						<span class="shortcut-note" role="status">{saveNote}</span>
					{:else}
						Click a shortcut, then press the keys you want. The close box turns it off.
					{/if}
				</div>
			{/if}

			{#if shortcutStatus && shortcutStatus.mechanism !== 'in_process'}
				<div
					class="shortcut-status"
					class:shortcut-status-warning={!['gnome', 'kde', 'kde_connecting'].includes(shortcutStatus.mechanism)}
					role="status"
				>
					{shortcutStatus.message}
					{#if shortcutStatus.commands.length > 0}
						<ul class="shortcut-commands">
							{#each shortcutStatus.commands as command (command.label)}
								<li>
									<span class="shortcut-command-label">{command.label}</span>
									<code>{command.command}</code>
									{#if command.accelerator}
										<span class="shortcut-command-accel">{command.accelerator}</span>
									{/if}
								</li>
							{/each}
						</ul>
					{/if}
				</div>
			{/if}
		{/if}

		<div class="section-divider"></div>
		<div class="section-label">History</div>
		<div class="field-hint">
			Deleted clips rest in the graveyard for 24 hours before they are removed for good.
		</div>
		<div class="settings-actions inline-actions">
			<Button onclick={() => (showGraveyard = true)}>Open Graveyard</Button>
		</div>

		<div class="section-divider"></div>
		<div class="section-label">History Limits</div>
		<div class="field-hint">
			Copywraith removes old clips by itself when they pass a limit. 0 means no limit. Starred clips
			always stay. With a saved server, pending uploads stay too. Imported and restored clips
			get 24 hours before cleanup. Cleanup removes clips permanently from this device.
			Preview Cleanup and Clean Up Now use your saved server settings.
		</div>
		<div class="retention-grid">
			<div class="s7-form-group">
				<label for="retention-days">Days</label>
				<input
					id="retention-days"
					type="number"
					min="0"
					step="1"
					class="s7-input"
					bind:value={retentionMaxAgeDays}
					oninput={clearRetentionPreview}
				/>
			</div>
			<div class="s7-form-group">
				<label for="retention-entries">Max clips</label>
				<input
					id="retention-entries"
					type="number"
					min="0"
					step="1"
					class="s7-input"
					bind:value={retentionMaxEntries}
					oninput={clearRetentionPreview}
				/>
			</div>
			<div class="s7-form-group">
				<label for="retention-mb">Max MB</label>
				<input
					id="retention-mb"
					type="number"
					min="0"
					step="1"
					class="s7-input"
					bind:value={retentionMaxMb}
					oninput={clearRetentionPreview}
				/>
			</div>
		</div>
		<div class="settings-actions inline-actions">
			<Button onclick={handlePreviewRetention} disabled={retentionBusy}>Preview Cleanup</Button>
			<Button
				onclick={handleApplyRetention}
				disabled={retentionBusy || !retentionPreview}
			>
				{retentionBusy ? 'Working...' : 'Clean Up Now'}
			</Button>
		</div>
		{#if retentionError}
			<div class="field-error" role="alert">{retentionError}</div>
		{/if}
		{#if retentionPreview}
			<div class="retention-summary" role="status" bind:this={retentionSummaryEl}>
				{formatRetentionPreview(retentionPreview, currentRetentionLimits())}
			</div>
		{/if}

		<div class="section-divider"></div>
		<div class="section-label">Storage</div>
		{#if storageUsage}
			<div class="storage-usage" role="status">
				<div>
					{formatCount(storageUsage.total_entries)} active clip{storageUsage.total_entries === 1 ? '' : 's'}. Storage including the graveyard uses
					{formatBytes(storageUsage.db_bytes +
						storageUsage.wal_bytes +
						storageUsage.shm_bytes +
						storageUsage.blob_bytes)} on this device:
					{formatBytes(storageUsage.text_bytes)} text, {formatBytes(storageUsage.blob_bytes)} pictures and files.
				</div>
				{#if storageUsage.missing_blobs > 0}
					<div class="storage-warning">
						{blobProblemText(storageUsage.missing_blobs, "missing and can't be pasted.")}
					</div>
				{/if}
				{#if storageUsage.corrupt_blobs > 0}
					<div class="storage-warning">
						{blobProblemText(storageUsage.corrupt_blobs, 'damaged.')}
					</div>
				{/if}
				{#if storageUsage.orphan_blobs > 0}
					<div>
						Leftover files without a clip: {formatCount(storageUsage.orphan_blobs)} ({formatBytes(storageUsage.orphan_blob_bytes)}).
					</div>
				{/if}
			</div>
		{:else if storageUsageError}
			<div class="field-error" role="alert">{storageUsageError}</div>
		{:else}
			<div class="field-hint" role="status">Reading storage use...</div>
		{/if}

		{#if !$isMobile}
			<div class="section-divider"></div>
			<div class="section-label">Backup</div>
			<div class="field-hint backup-hint">
				Anyone with the file can read it. Clips marked sensitive on this device are left out
				unless you include them. Local-only clips are included. Imports do not refill the server.
			</div>
			<Checkbox checked={includeSensitive} onchange={(checked) => (includeSensitive = checked)}>
				Include sensitive clips
			</Checkbox>
			<div class="settings-actions inline-actions">
				<Button onclick={handleExportHistory} disabled={exportBusy || importBusy}>
					{exportBusy ? 'Exporting...' : 'Export History'}
				</Button>
				<Button onclick={triggerImport} disabled={exportBusy || importBusy}>
					{importBusy ? 'Importing...' : 'Import History'}
				</Button>
				<input
					bind:this={importInput}
					class="file-input"
					type="file"
					accept=".jsonl,application/json"
					onchange={handleImportHistoryFile}
					tabindex="-1"
					aria-hidden="true"
				/>
			</div>
			{#if backupError}
				<div class="field-error" role="alert">{backupError}</div>
			{/if}
			{#if backupMessage}
				<div class="backup-status" role="status">{backupMessage}</div>
			{/if}
		{/if}

		<div class="section-divider"></div>
		<div class="section-label">About</div>
		<div class="field-hint">
			Copywraith's own code is public domain (Unlicense). Bundled third-party components keep
			their own licenses.
		</div>
		<div class="settings-actions inline-actions">
			<Button onclick={handleOpenLicenses}>Open-Source Licenses</Button>
		</div>

		<div class="settings-actions s7-actions">
			<Button onclick={onclose}>Cancel</Button>
			<Button variant="primary" onclick={handleSave} disabled={isSaving || hasShortcutProblem}>
				{isSaving ? 'Saving...' : 'Save'}
			</Button>
		</div>
	</div>
{/snippet}

<!-- On a phone the viewport caps the width; landscape gets the extra room. -->
<MovableDialog title="Settings" {onclose} width={$isMobile ? '560px' : '380px'}>
	{#if isLoadingSettings}
		<div class="settings-state" class:mobile={$isMobile} role="status">Loading settings...</div>
	{:else if loadError}
		<div class="settings-state" class:mobile={$isMobile} role="alert">
			<div class="settings-state-message">{loadError}</div>
			<div class="settings-actions s7-actions">
				<Button onclick={onclose}>Cancel</Button>
				<Button variant="primary" onclick={loadSettings}>Retry</Button>
			</div>
		</div>
	{:else}
		{@render settingsForm()}
	{/if}
</MovableDialog>

{#if showLicenses}
	<LicensesDialog onclose={() => (showLicenses = false)} />
{/if}

{#if showGraveyard}
	<GraveyardDialog onclose={() => (showGraveyard = false)} />
{/if}

{#if pendingRetention}
	<ConfirmDialog
		message={pendingRetentionMessage}
		okText="Remove"
		cancelText="Cancel"
		onconfirm={handleConfirmRetention}
		oncancel={handleCancelRetention}
	/>
{/if}

<style>
	.settings-form {
		display: flex;
		flex-direction: column;
		gap: 12px;
		padding: 8px 0;
	}

	.settings-state {
		display: flex;
		flex-direction: column;
		gap: 12px;
		padding: 16px 8px 8px;
		font-size: 12px;
		line-height: 1.4;
	}

	label {
		font-size: 12px;
		font-weight: bold;
		margin-bottom: 2px;
	}

	.section-divider {
		border-top: 1px solid #ccc;
		margin: 4px 0 0 0;
	}

	.section-label {
		font-size: 12px;
		font-weight: bold;
		color: #333;
	}

	.shortcut-fields {
		display: grid;
		gap: 7px;
	}

	.shortcut-note {
		color: #a01717;
		font-weight: bold;
	}

	.shortcut-hint {
		font-size: 10px;
		color: #888;
		line-height: 1.3;
	}

	.retention-grid {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: 8px;
	}

	.retention-grid :global(.s7-form-group) {
		min-width: 0;
	}

	.backup-hint {
		color: #8a2b00;
	}

	.file-input {
		display: none;
	}

	.storage-warning {
		color: #a01717;
		font-weight: bold;
	}

	.retention-summary,
	.storage-usage,
	.backup-status {
		border: 1px solid #999;
		background: #f5f5f5;
		padding: 5px 6px;
		font-size: 10px;
		line-height: 1.4;
		color: #333;
		overflow-wrap: anywhere;
	}

	.mobile .retention-summary,
	.mobile .storage-usage,
	.mobile .backup-status {
		font-size: 16px;
		line-height: 20px;
		padding: 8px;
	}

	.mobile :global(.sys7-checkbox) {
		min-height: 44px;
	}

	.shortcut-status {
		font-size: 10px;
		line-height: 1.35;
		color: #333;
		border: 1px solid #999;
		background: #f0f0f0;
		padding: 5px 6px;
		margin-top: 4px;
	}

	.shortcut-status-warning {
		border-color: #a08000;
		background: #fff8e0;
	}

	.shortcut-commands {
		list-style: none;
		margin: 4px 0 0;
		padding: 0;
	}

	.shortcut-commands li {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 4px;
		margin-top: 2px;
	}

	.shortcut-commands code {
		font-size: 10px;
		word-break: break-all;
	}

	.shortcut-command-label {
		font-weight: bold;
	}

	.shortcut-command-accel {
		color: #666;
	}

	.field-hint {
		font-size: 10px;
		color: #666;
		line-height: 1.35;
		margin-top: 2px;
	}

	.remove-password {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 10px;
		font-weight: normal;
		color: #444;
		margin: 0;
		cursor: pointer;
	}

	.mobile .remove-password {
		font-size: 16px;
		line-height: 20px;
		min-height: 32px;
	}

	.field-error {
		font-size: 10px;
		color: #a01717;
		line-height: 1.35;
		margin-top: 2px;
		font-weight: bold;
	}

	:global(.s7-dialog .s7-form-group) {
		display: flex;
		flex-direction: column;
		gap: 4px;
	}

	:global(.s7-dialog .s7-input) {
		width: 100%;
		box-sizing: border-box;
	}

	:global(.s7-dialog .settings-actions) {
		display: flex;
		justify-content: flex-end;
		gap: 10px;
		padding-top: 4px;
	}

	:global(.s7-dialog .inline-actions) {
		justify-content: flex-start;
		flex-wrap: wrap;
	}

	.shizuku-status {
		padding: 6px;
		border: 1px solid #999;
		background: #f5f5f5;
		font-size: 10px;
		line-height: 1.35;
		color: #444;
	}

	.shizuku-status.listening {
		border-color: #2f6d35;
		background: #e7f4e7;
	}

	/*
	 * Phone layout. The dialog sits inside .s7-root there, so text without its
	 * own font-size would be Geneva 24px and the desktop 10-12px sizes are
	 * illegible in Geneva; 16px is the font's crisp 1x size. Labels use the
	 * library's control font so they read like System 7 dialog captions.
	 */
	.mobile label,
	.mobile .section-label {
		font-family: 'Sysfont', 'Chicago', sans-serif !important;
		font-size: 18px;
		font-weight: 400;
		letter-spacing: 1px;
		font-feature-settings:
			'liga' off,
			'clig' off,
			'calt' off;
		color: #000;
	}

	.mobile .section-label {
		margin-top: 4px;
	}

	.mobile .field-hint,
	.mobile .field-error,
	.mobile .shizuku-status,
	.settings-state.mobile,
	.mobile .settings-state-message {
		font-size: 16px;
		line-height: 20px;
	}

	.mobile .shizuku-status {
		padding: 8px;
	}

	.mobile .s7-form-group {
		margin-bottom: 4px;
	}

	.mobile .s7-input {
		height: 44px;
		padding: 0 8px;
	}

	.mobile :global(.sys7-btn) {
		min-height: 44px;
	}

	.mobile .inline-actions {
		flex-direction: column;
		align-items: stretch;
		gap: 8px;
	}

	/* Equal-width Cancel/Save (and Cancel/Retry) halves are easier to hit. */
	.mobile .s7-actions {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		align-items: center;
	}

	.mobile .s7-actions :global(.sys7-btn) {
		width: 100%;
	}

	/*
	 * On a phone the form is its own scroll area, sized so the whole dialog
	 * fits the viewport: 94px is the backdrop margin plus the dialog frame,
	 * title bar and body padding, with 1px spare for rounding. Scrolling here
	 * rather than in the dialog body keeps the title bar from being squeezed
	 * and lets the button row stick to the bottom, so Save stays reachable.
	 */
	.settings-form.mobile {
		box-sizing: border-box;
		max-height: calc(
			100vh - env(safe-area-inset-top, 0px) - env(safe-area-inset-bottom, 0px) - 94px
		);
		overflow-y: auto;
		padding-bottom: 0;
		/* Focus scrolling must not park a field under the pinned button row. */
		scroll-padding-bottom: 64px;
	}

	@supports (height: 100dvh) {
		.settings-form.mobile {
			max-height: calc(
				100dvh - env(safe-area-inset-top, 0px) - env(safe-area-inset-bottom, 0px) - 94px
			);
		}
	}

	/* The bottom padding leaves room for the Save button's outer ring. */
	.settings-form.mobile > .s7-actions {
		position: sticky;
		bottom: 0;
		z-index: 1;
		margin-top: 4px;
		padding: 12px 0 4px;
		border-top: 1px solid #000;
		background: var(--system7-color-paper, #fff);
		/* Covers the sub-pixel strip left under the row at fractional DPRs. */
		box-shadow: 0 2px 0 var(--system7-color-paper, #fff);
	}
</style>
