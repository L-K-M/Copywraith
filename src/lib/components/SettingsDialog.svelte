<script lang="ts">
	import { Button, Checkbox, MovableDialog } from '@lkmc/system7-ui';
	import LicensesDialog from '#lib/components/LicensesDialog.svelte';
	import { TauriService } from '#lib/tauri.ts';
	import { isMobile } from '#lib/util/platform.ts';
	import { notify } from '#lib/util/notifications.ts';
	import { onMount } from 'svelte';
	import type { ShortcutStatus } from '#lib/types.ts';
	import { bearerPasswordProblem } from '#lib/util/password.ts';
	import { loadEntries } from '#lib/util/clipboardStore.ts';
	import { readBlobInChunks } from '#lib/util/readBlobInChunks.ts';

	let { onclose }: { onclose: () => void } = $props();

	let primaryServerUrl = $state('');
	let fallbackServerUrl = $state('');
	let primaryUrlError = $state('');
	let fallbackUrlError = $state('');
	let apiKey = $state('');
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
	let showLicenses = $state(false);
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
			primaryServerUrl = settings.server_url_primary;
			fallbackServerUrl = settings.server_url_fallback;
			apiKey = settings.api_key;
			shortcutTogglePopup = settings.shortcut_toggle_popup;
			shortcutStarredPopup = settings.shortcut_starred_popup;
			shortcutPastePlaintext = settings.shortcut_paste_plaintext;
			shizukuClipboardEnabled = settings.shizuku_clipboard_enabled;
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
		// Validate URLs before saving so misconfiguration surfaces here instead of
		// silently failing later at sync time.
		primaryUrlError = validateServerUrl(primaryServerUrl) ?? '';
		fallbackUrlError = validateServerUrl(fallbackServerUrl) ?? '';
		// Servers never accept a password shorter than eight characters, so a
		// shorter one can only fail later, at sync time. Empty means "not set".
		apiKeyError =
			apiKey && apiKey.length < 8
				? 'Server passwords have at least 8 characters.'
				: (bearerPasswordProblem(apiKey) ?? '');
		if (primaryUrlError || fallbackUrlError || apiKeyError) {
			notify('error', 'Please fix the highlighted fields before saving.');
			return;
		}
		isSaving = true;
		try {
			await TauriService.updateSettings({
				server_url_primary: normalizeServerUrl(primaryServerUrl),
				server_url_fallback: normalizeServerUrl(fallbackServerUrl),
				api_key: apiKey,
				shortcut_toggle_popup: shortcutTogglePopup,
				shortcut_starred_popup: shortcutStarredPopup,
				shortcut_paste_plaintext: shortcutPastePlaintext,
				shizuku_clipboard_enabled: shizukuClipboardEnabled
			});
			if (!$isMobile) {
				await TauriService.reregisterShortcuts();
				await refreshShortcutStatus();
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
			void TauriService.syncNow().catch((e) => {
				console.error('Failed to refresh sync status after saving settings:', e);
			});
			notify('success', 'Settings saved');
			onclose();
		} catch (e) {
			notify('error', `Failed to save settings: ${e}`);
		} finally {
			isSaving = false;
		}
	}

	async function refreshShortcutStatus() {
		try {
			shortcutStatus = await TauriService.getShortcutStatus();
		} catch (e) {
			console.error('Failed to read the global-shortcut status:', e);
			shortcutStatus = null;
		}
	}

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
				backupMessage += ' They stay on this device; a clip you star is sent to the server.';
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

	/// Returns an error message if the URL is malformed, or null if it's valid.
	/// An empty string is valid and means "not configured".
	function validateServerUrl(raw: string): string | null {
		const trimmed = raw.trim();
		if (trimmed === '') {
			return null;
		}

		let parsed: URL;
		try {
			parsed = new URL(trimmed);
		} catch {
			return 'Enter a full URL, e.g. http://192.168.1.5:3742';
		}

		if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
			return 'URL must start with http:// or https://';
		}
		if (!parsed.hostname) {
			return 'URL is missing a host name.';
		}
		return null;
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
				placeholder="Password from admin UI"
				bind:value={apiKey}
				aria-invalid={apiKeyError ? 'true' : undefined}
				oninput={() => (apiKeyError = '')}
			/>
			{#if apiKeyError}
				<div class="field-error" role="alert">{apiKeyError}</div>
			{/if}
			<div class="field-hint">
				Use the same password configured on the server admin UI. Copywraith sends it as an
				Authorization: Bearer header.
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

			{#if !shortcutStatus?.mechanism.startsWith('kde')}
				<div class="s7-form-group">
					<label for="shortcut-toggle">Toggle Popup</label>
					<input
						id="shortcut-toggle"
						type="text"
						class="s7-input"
						placeholder="CmdOrCtrl+Shift+V"
						bind:value={shortcutTogglePopup}
					/>
				</div>

				<div class="s7-form-group">
					<label for="shortcut-starred">Starred Popup</label>
					<input
						id="shortcut-starred"
						type="text"
						class="s7-input"
						placeholder="CmdOrCtrl+Shift+B"
						bind:value={shortcutStarredPopup}
					/>
				</div>

				<div class="s7-form-group">
					<label for="shortcut-plaintext">Paste as Plaintext</label>
					<input
						id="shortcut-plaintext"
						type="text"
						class="s7-input"
						placeholder="CmdOrCtrl+Shift+Alt+V"
						bind:value={shortcutPastePlaintext}
					/>
				</div>

			{/if}

			<div class="shortcut-hint">
				{#if shortcutStatus?.mechanism.startsWith('kde')}
					{#if shortcutStatus.mechanism === 'kde_unavailable'}
						KDE shortcuts are unavailable. Use the commands below and check the status for recovery steps.
					{:else}
						KDE manages these shortcuts. Assign or disable them in System Settings.
					{/if}
					<button class="s7-button" type="button" onclick={refreshShortcutStatus}>Refresh status</button>
				{:else}
					Use format: CmdOrCtrl+Shift+Key. Leave empty to disable.
				{/if}
			</div>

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

		{#if !$isMobile}
			<div class="section-divider"></div>
			<div class="section-label">Backup</div>
			<div class="field-hint backup-hint">
				The file is readable by anyone who can open it. Clips that look like passwords or
				tokens are left out unless you tick the box.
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
			<Button variant="primary" onclick={handleSave} disabled={isSaving}>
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

	.shortcut-hint {
		font-size: 10px;
		color: #888;
		line-height: 1.3;
	}

	.backup-hint {
		color: #8a2b00;
	}

	.file-input {
		display: none;
	}

	.backup-status {
		border: 1px solid #999;
		background: #f5f5f5;
		padding: 5px 6px;
		font-size: 10px;
		line-height: 1.4;
		color: #333;
		overflow-wrap: anywhere;
	}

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
