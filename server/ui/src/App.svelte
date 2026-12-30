<script lang="ts">
	import { onMount } from 'svelte';
	import {
		TitleBar,
		DataTable,
		Button,
		Checkbox,
		Dropdown,
		ErrorBanner,
		ConfirmDialog,
		MovableDialog,
		ProgressBar
	} from '@lkmc/system7-ui';
	import * as api from './lib/api';
	import { bearerPasswordProblem } from './lib/password';
	import type { EntryResponse, AuthStatusResponse } from './lib/types';
	import EntryRow from './lib/EntryRow.svelte';
	import EntryDetail from './lib/EntryDetail.svelte';

	const PAGE_SIZE = 50;

	// Auth state
	type AppScreen = 'loading' | 'unreachable' | 'setup' | 'unlock' | 'main';
	let screen: AppScreen = $state('loading');
	let authError = $state('');

	// Password form state
	let passwordInput = $state('');
	let passwordConfirm = $state('');
	let showPassword = $state(false);
	let isAuthLoading = $state(false);
	let passwordField: HTMLInputElement | undefined = $state();
	let confirmField: HTMLInputElement | undefined = $state();

	// Password change dialog
	let showChangePassword = $state(false);
	let newPassword = $state('');
	let confirmNewPassword = $state('');
	let passwordChangeError = $state('');
	let passwordChangeBusy = $state(false);
	let newPasswordField: HTMLInputElement | undefined = $state();
	let confirmNewPasswordField: HTMLInputElement | undefined = $state();
	let statusMessage = $state('');

	// State
	let entries: EntryResponse[] = $state([]);
	let totalEntries = $state(0);
	let hasMore = $state(false);
	let currentOffset = $state(0);
	let isLoading = $state(true);
	let errorMessage = $state('');

	// Filters
	let searchQuery = $state('');
	let typeFilter = $state('');
	let starredOnly = $state(false);

	// Stats
	let statsVersion = $state('v--');

	// Modals
	let detailEntry: EntryResponse | null = $state(null);
	let pendingDeleteId: string | null = $state(null);

	let debounceTimer: ReturnType<typeof setTimeout> | null = null;
	let loadRequestId = 0;

	const typeOptions = [
		{ value: '', label: 'All types' },
		{ value: 'text', label: 'Text' },
		{ value: 'html', label: 'HTML' },
		{ value: 'rtf', label: 'RTF' },
		{ value: 'image', label: 'Image' },
		{ value: 'file', label: 'File' }
	];

	const columns = [
		{ key: 'star', label: '', width: '30px' },
		{ key: 'type', label: 'Type', width: '56px' },
		{ key: 'content', label: 'Content' },
		{ key: 'created', label: 'Created', width: '190px' },
		{ key: 'actions', label: 'Actions', width: '132px' }
	];

	onMount(() => {
		void checkAuthStatus();
	});

	async function checkAuthStatus() {
		screen = 'loading';
		authError = '';
		showPassword = false;
		try {
			const status: AuthStatusResponse = await api.fetchAuthStatus();
			if (!status.initialized) {
				resetAuthForm();
				screen = 'setup';
			} else if (!api.getSessionPassword()) {
				resetAuthForm();
				screen = 'unlock';
			} else {
				// Have a session password -- try to use it (will auto-unlock on first request)
				screen = 'main';
				await loadEntries();
			}
		} catch (_) {
			screen = 'unreachable';
		}
	}

	function resetAuthForm() {
		passwordInput = '';
		passwordConfirm = '';
		showPassword = false;
	}

	function enterUnlock(message = '') {
		loadRequestId += 1;
		clearDialogState();
		screen = 'unlock';
		authError = message;
		resetAuthForm();
		isLoading = false;
	}

	function clearDialogState() {
		// Dialog state belongs to the unlocked page; never let it survive a lock
		// or an expired session into the next unlock.
		detailEntry = null;
		pendingDeleteId = null;
		showChangePassword = false;
		passwordChangeError = '';
		statusMessage = '';
	}

	function focusFirstAuthError(field: HTMLInputElement | undefined) {
		field?.focus();
		field?.select();
	}

	async function handleSetup() {
		if (isAuthLoading) return;
		authError = '';
		if (passwordInput.length < 8) {
			authError = 'Password must be at least 8 characters.';
			focusFirstAuthError(passwordField);
			return;
		}
		const problem = bearerPasswordProblem(passwordInput);
		if (problem) {
			authError = problem;
			focusFirstAuthError(passwordField);
			return;
		}
		if (passwordInput !== passwordConfirm) {
			authError = 'Passwords do not match.';
			focusFirstAuthError(confirmField);
			return;
		}
		isAuthLoading = true;
		try {
			await api.setupPassword(passwordInput);
			resetAuthForm();
			screen = 'main';
			await loadEntries();
		} catch (e: any) {
			authError = e.message || 'Setup failed';
			focusFirstAuthError(passwordField);
		} finally {
			isAuthLoading = false;
		}
	}

	async function handleUnlock() {
		if (isAuthLoading) return;
		authError = '';
		if (!passwordInput) {
			authError = 'Please enter your password.';
			focusFirstAuthError(passwordField);
			return;
		}
		isAuthLoading = true;
		try {
			await api.unlockServer(passwordInput);
			passwordInput = '';
			passwordConfirm = '';
			showPassword = false;
			screen = 'main';
			await loadEntries();
		} catch (e: any) {
			authError = e.message || 'Unlock failed';
			focusFirstAuthError(passwordField);
		} finally {
			isAuthLoading = false;
		}
	}

	async function handleLock() {
		loadRequestId += 1;
		let warning = '';
		try {
			await api.lockServer();
		} catch (_) {
			warning = 'This browser session was locked, but the server did not confirm the lock. Unlock again when the server is reachable.';
		}
		enterUnlock(warning);
		entries = [];
		totalEntries = 0;
		hasMore = false;
	}

	function openChangePassword() {
		newPassword = '';
		confirmNewPassword = '';
		passwordChangeError = '';
		showChangePassword = true;
	}

	function closeChangePassword() {
		if (passwordChangeBusy) return;
		showChangePassword = false;
		newPassword = '';
		confirmNewPassword = '';
		passwordChangeError = '';
	}

	async function handleChangePassword() {
		if (passwordChangeBusy) return;
		passwordChangeError = '';
		if (newPassword.length < 8) {
			passwordChangeError = 'Password must be at least 8 characters.';
			newPasswordField?.focus();
			return;
		}
		const problem = bearerPasswordProblem(newPassword);
		if (problem) {
			passwordChangeError = problem;
			newPasswordField?.focus();
			return;
		}
		if (newPassword !== confirmNewPassword) {
			passwordChangeError = 'Passwords do not match.';
			confirmNewPasswordField?.focus();
			return;
		}
		const currentPassword = api.getSessionPassword();
		if (!currentPassword) {
			showChangePassword = false;
			enterUnlock('Your session expired. Enter your password to continue.');
			return;
		}
		passwordChangeBusy = true;
		try {
			await api.changePassword(currentPassword, newPassword);
			showChangePassword = false;
			newPassword = '';
			confirmNewPassword = '';
			statusMessage = 'Password changed. Use the new password on your other devices.';
		} catch (e: any) {
			if (e.message === 'Unauthorized') {
				showChangePassword = false;
				enterUnlock('Your session expired. Enter your password to continue.');
				return;
			}
			passwordChangeError = `Could not change password: ${e.message || 'unknown error'}`;
		} finally {
			passwordChangeBusy = false;
		}
	}

	async function loadEntries() {
		const requestId = ++loadRequestId;
		const request = {
			offset: currentOffset,
			search: searchQuery || undefined,
			contentType: typeFilter || undefined,
			starredOnly: starredOnly || undefined
		};
		isLoading = true;
		errorMessage = '';
		try {
			const data = await api.fetchEntries({
				limit: PAGE_SIZE,
				offset: request.offset,
				search: request.search,
				content_type: request.contentType,
				starred_only: request.starredOnly
			});
			if (requestId !== loadRequestId) return;

			if (data.entries.length === 0 && data.total > 0 && request.offset >= data.total) {
				currentOffset = Math.floor((data.total - 1) / PAGE_SIZE) * PAGE_SIZE;
				void loadEntries();
				return;
			}

			entries = data.entries;
			totalEntries = data.total;
			hasMore = data.has_more;
			updateStats();
		} catch (e: any) {
			if (requestId !== loadRequestId) return;
			if (e.message === 'Unauthorized') {
				enterUnlock('Your session expired. Enter your password to continue.');
				return;
			}
			errorMessage = `Failed to load entries: ${e.message}`;
		} finally {
			if (requestId === loadRequestId) {
				isLoading = false;
			}
		}
	}

	async function updateStats() {
		try {
			const health = await api.fetchHealth();
			statsVersion = `v${health.version}`;
		} catch (_) {}
	}

	function debouncedSearch() {
		if (debounceTimer) clearTimeout(debounceTimer);
		loadRequestId += 1;
		isLoading = true;
		debounceTimer = setTimeout(() => {
			currentOffset = 0;
			loadEntries();
		}, 300);
	}

	function handleFilterChange() {
		if (debounceTimer) clearTimeout(debounceTimer);
		currentOffset = 0;
		void loadEntries();
	}

	async function handleToggleStar(id: string, currentStarred: boolean) {
		try {
			await api.toggleStar(id, !currentStarred);
			loadEntries();
		} catch (e: any) {
			errorMessage = `Failed to update entry: ${e.message}`;
		}
	}

	async function handleView(id: string) {
		try {
			const entry = await api.fetchEntry(id);
			detailEntry = entry;
		} catch (e: any) {
			errorMessage = `Failed to load entry: ${e.message}`;
		}
	}

	async function handleDownloadById(id: string) {
		try {
			const entry = await api.fetchEntry(id);
			await triggerDownload(entry);
		} catch (e: any) {
			if (e.message === 'Unauthorized') {
				screen = 'unlock';
				return;
			}
			errorMessage = `Failed to download entry: ${e.message}`;
		}
	}

	async function handleDownloadEntry(entry: EntryResponse) {
		try {
			await triggerDownload(entry);
		} catch (e: any) {
			if (e.message === 'Unauthorized') {
				screen = 'unlock';
				return;
			}
			errorMessage = `Failed to download entry: ${e.message}`;
		}
	}

	function extensionFromMime(mimeType: string): string {
		switch (mimeType.toLowerCase()) {
			case 'image/png':
				return 'png';
			case 'image/jpeg':
				return 'jpg';
			case 'image/gif':
				return 'gif';
			case 'image/webp':
				return 'webp';
			case 'image/bmp':
				return 'bmp';
			default:
				return 'png';
		}
	}

	async function triggerDownload(entry: EntryResponse) {
		if (entry.content_type === 'image' && entry.blob_url) {
			const blob = await api.fetchBlob(entry.blob_url);
			const objectUrl = URL.createObjectURL(blob);
			const extension = extensionFromMime(blob.type || 'image/png');
			const a = document.createElement('a');
			a.href = objectUrl;
			a.download = `clipboard-${entry.id.substring(0, 8)}.${extension}`;
			document.body.appendChild(a);
			a.click();
			document.body.removeChild(a);
			URL.revokeObjectURL(objectUrl);
		} else {
			const html = entry.flavors?.text_html ?? (entry.content_type === 'html' ? entry.text_content : null);
			const rtf = entry.flavors?.text_rtf ?? (entry.content_type === 'rtf' ? entry.text_content : null);
			const plain = entry.flavors?.text_plain ?? entry.text_content;

			const payload = html || rtf || plain;
			if (!payload) return;

			const ext = html ? 'html' : rtf ? 'rtf' : 'txt';
			const mime = html ? 'text/html' : rtf ? 'application/rtf' : 'text/plain';
			const blob = new Blob([payload], { type: mime });
			const url = URL.createObjectURL(blob);
			const a = document.createElement('a');
			a.href = url;
			a.download = `clipboard-${entry.id.substring(0, 8)}.${ext}`;
			document.body.appendChild(a);
			a.click();
			document.body.removeChild(a);
			URL.revokeObjectURL(url);
		}
	}

	function handleAskDelete(id: string) {
		pendingDeleteId = id;
	}

	async function handleConfirmDelete() {
		if (!pendingDeleteId) return;
		try {
			await api.deleteEntry(pendingDeleteId);
			pendingDeleteId = null;
			if (entries.length === 1 && currentOffset > 0) {
				currentOffset = Math.max(0, currentOffset - PAGE_SIZE);
			}
			void loadEntries();
		} catch (e: any) {
			pendingDeleteId = null;
			errorMessage = `Failed to delete entry: ${e.message}`;
		}
	}

	function prevPage() {
		if (isLoading) return;
		currentOffset = Math.max(0, currentOffset - PAGE_SIZE);
		void loadEntries();
	}

	function nextPage() {
		if (!isLoading && hasMore) {
			currentOffset += PAGE_SIZE;
			void loadEntries();
		}
	}

	function handleKeydown(e: KeyboardEvent) {
		if (e.key === 'Escape') {
			detailEntry = null;
			pendingDeleteId = null;
		}
		const target = e.target;
		const isEditing =
			target instanceof HTMLInputElement ||
			target instanceof HTMLTextAreaElement ||
			target instanceof HTMLSelectElement ||
			(target instanceof HTMLElement && target.isContentEditable);
		const dialogOpen =
			detailEntry !== null || pendingDeleteId !== null || showChangePassword;
		if (e.key === '/' && !isEditing && !dialogOpen) {
			e.preventDefault();
			document.getElementById('search-input')?.focus();
		}
	}
</script>

<svelte:window onkeydown={handleKeydown} />

{#if screen === 'loading' || screen === 'unreachable' || screen === 'setup' || screen === 'unlock'}
	<div class="auth-screen">
		<div class="window s7-root auth-window">
			{#if screen === 'loading'}
				<TitleBar title="Copywraith" />
				<div class="auth-content auth-loading">
					<p>Connecting to server...</p>
					<ProgressBar indeterminate height={12} ariaLabel="Connecting to server" />
				</div>
			{:else if screen === 'unreachable'}
				<TitleBar title="Copywraith" />
				<div class="auth-content">
					<h2 class="auth-heading">Can't Reach Server</h2>
					<p class="auth-description">
						Copywraith could not reach the server. Check that it is running and that this
						device is connected to it.
					</p>
					<div class="auth-actions">
						<Button onclick={checkAuthStatus}>Try Again</Button>
					</div>
				</div>
			{:else if screen === 'setup'}
				<TitleBar title="Copywraith Setup" />
				<form class="auth-content" onsubmit={(e) => { e.preventDefault(); void handleSetup(); }} novalidate>
					<h2 class="auth-heading">Create Password</h2>
					<p class="auth-description">
						Set a password to protect clipboard data. Entries stored on this server are
						encrypted with this password.
					</p>
					{#if authError}
						<ErrorBanner message={authError} onclose={() => (authError = '')} />
					{/if}
					<div class="auth-field">
						<label class="auth-label" for="setup-password">Password</label>
						<!-- svelte-ignore a11y_autofocus -->
						<input
							id="setup-password"
							name="new-password"
							class={authError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={passwordInput}
							bind:this={passwordField}
							autocomplete="new-password"
							aria-describedby="setup-password-hint"
							aria-invalid={authError ? 'true' : undefined}
							autofocus
						/>
						<p id="setup-password-hint" class="auth-hint">
							At least 8 characters. Letters, digits, punctuation and spaces only.
						</p>
					</div>
					<div class="auth-field">
						<label class="auth-label" for="setup-confirm">Confirm password</label>
						<input
							id="setup-confirm"
							name="confirm-password"
							class={authError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={passwordConfirm}
							bind:this={confirmField}
							autocomplete="new-password"
							aria-invalid={authError ? 'true' : undefined}
						/>
					</div>
					<Checkbox label="Show password" bind:checked={showPassword} />
					<div class="auth-actions">
						<Button type="submit" disabled={isAuthLoading}>
							{isAuthLoading ? 'Setting up...' : 'Create Password'}
						</Button>
					</div>
				</form>
			{:else}
				<TitleBar title="Copywraith Unlock" />
				<form class="auth-content" onsubmit={(e) => { e.preventDefault(); void handleUnlock(); }} novalidate>
					<h2 class="auth-heading">Unlock Server</h2>
					<p class="auth-description">
						Enter your password to access clipboard history.
					</p>
					{#if authError}
						<ErrorBanner message={authError} onclose={() => (authError = '')} />
					{/if}
					<div class="auth-field">
						<label class="auth-label" for="unlock-password">Password</label>
						<!-- svelte-ignore a11y_autofocus -->
						<input
							id="unlock-password"
							name="password"
							class={authError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={passwordInput}
							bind:this={passwordField}
							autocomplete="current-password"
							aria-invalid={authError ? 'true' : undefined}
							autofocus
						/>
					</div>
					<Checkbox label="Show password" bind:checked={showPassword} />
					<div class="auth-actions">
						<Button type="submit" disabled={isAuthLoading}>
							{isAuthLoading ? 'Unlocking...' : 'Unlock'}
						</Button>
					</div>
				</form>
			{/if}
		</div>
	</div>
{:else}
	<div class="window s7-root">
		<TitleBar title="Copywraith Admin" />

		<div class="content">
			{#if errorMessage}
				<ErrorBanner message={errorMessage} onclose={() => (errorMessage = '')} />
			{/if}

			{#if statusMessage}
				<div class="status-banner" role="status">
					<span>{statusMessage}</span>
					<button
						type="button"
						class="status-dismiss"
						aria-label="Dismiss message"
						onclick={() => (statusMessage = '')}
					>
						Dismiss
					</button>
				</div>
			{/if}

			<div class="toolbar">
				<input
					id="search-input"
					class="s7-input search-input"
					type="text"
					placeholder="Search entries..."
					bind:value={searchQuery}
					oninput={debouncedSearch}
				/>
				<Dropdown
					options={typeOptions}
					bind:value={typeFilter}
					onchange={handleFilterChange}
				/>
				<Checkbox
					label="Starred only"
					bind:checked={starredOnly}
					onchange={handleFilterChange}
				/>
				<Button onclick={loadEntries}>Refresh</Button>
				{#if api.getSessionPassword()}
					<Button onclick={openChangePassword}>Change Password</Button>
					<Button onclick={handleLock}>Lock</Button>
				{/if}
			</div>

			<div class="table-container">
				<DataTable
					{columns}
					loading={isLoading}
					loadingText="Loading entries..."
					empty={entries.length === 0 && !isLoading}
					emptyText="No clipboard entries found."
				>
					{#each entries as entry (entry.id)}
						<EntryRow
							{entry}
							onstar={handleToggleStar}
							onview={handleView}
							ondownload={handleDownloadById}
							ondelete={handleAskDelete}
						/>
					{/each}
				</DataTable>
			</div>

			<div class="footer-bar">
				<div class="pagination">
					<Button onclick={prevPage} disabled={isLoading || currentOffset === 0 || totalEntries === 0}
						>&lt; Prev</Button
					>
					<span class="page-info">
						{#if totalEntries === 0}
							0 entries
						{:else}
							{currentOffset + 1}-{Math.min(currentOffset + PAGE_SIZE, totalEntries)} of {totalEntries}
						{/if}
					</span>
					<Button onclick={nextPage} disabled={isLoading || !hasMore || totalEntries === 0}>Next &gt;</Button>
				</div>
				<span class="footer-version">{statsVersion}</span>
			</div>
		</div>
	</div>

	{#if detailEntry}
		<EntryDetail
			entry={detailEntry}
			onclose={() => (detailEntry = null)}
			ondownload={handleDownloadEntry}
		/>
	{/if}

	{#if pendingDeleteId}
		<ConfirmDialog
			message="Are you sure you want to delete this entry? This cannot be undone."
			okText="Delete"
			cancelText="Cancel"
			onconfirm={handleConfirmDelete}
			oncancel={() => (pendingDeleteId = null)}
		/>
	{/if}

	{#if showChangePassword}
		<MovableDialog title="Change Password" width="min(420px, calc(100vw - 16px))" onclose={closeChangePassword}>
			<form class="password-form" onsubmit={(e) => { e.preventDefault(); void handleChangePassword(); }} novalidate>
				<p class="password-intro">
					Use the new password on every device that syncs with this server. The data itself stays
					readable; only the key that unlocks it changes.
				</p>
				{#if passwordChangeError}
					<div class="dialog-error" role="alert">{passwordChangeError}</div>
				{/if}
				<div class="auth-field">
					<label class="auth-label" for="change-new-password">New password</label>
					<!-- svelte-ignore a11y_autofocus -->
					<input
						id="change-new-password"
						name="new-password"
						class={passwordChangeError ? 's7-input auth-input invalid' : 's7-input auth-input'}
						type={showPassword ? 'text' : 'password'}
						bind:value={newPassword}
						bind:this={newPasswordField}
						autocomplete="new-password"
						aria-invalid={passwordChangeError ? 'true' : undefined}
						autofocus
					/>
					<p class="auth-hint">At least 8 characters. Letters, digits, punctuation and spaces only.</p>
				</div>
				<div class="auth-field">
					<label class="auth-label" for="change-confirm-password">Confirm new password</label>
					<input
						id="change-confirm-password"
						name="confirm-password"
						class={passwordChangeError ? 's7-input auth-input invalid' : 's7-input auth-input'}
						type={showPassword ? 'text' : 'password'}
						bind:value={confirmNewPassword}
						bind:this={confirmNewPasswordField}
						autocomplete="new-password"
						aria-invalid={passwordChangeError ? 'true' : undefined}
					/>
				</div>
				<Checkbox label="Show password" bind:checked={showPassword} />
				<div class="dialog-actions">
					<Button onclick={closeChangePassword} disabled={passwordChangeBusy}>Cancel</Button>
					<Button type="submit" variant="primary" disabled={passwordChangeBusy}>
						{passwordChangeBusy ? 'Changing...' : 'Change Password'}
					</Button>
				</div>
			</form>
		</MovableDialog>
	{/if}
{/if}

<style>
	/* Auth screens */
	.auth-screen {
		display: flex;
		align-items: center;
		justify-content: center;
		min-height: 100dvh;
		padding: 16px;
		box-sizing: border-box;
	}

	.auth-content {
		padding: 24px 28px 28px;
	}

	.auth-heading {
		margin: 0 0 8px;
		font-size: 22px;
		font-weight: bold;
	}

	.auth-description {
		margin: 0 0 18px;
		font-size: 16px;
		color: #444;
		line-height: 1.4;
	}

	.auth-field {
		margin-bottom: 14px;
	}

	.auth-label {
		display: block;
		font-size: 16px;
		line-height: 1.3;
		margin-bottom: 4px;
	}

	.auth-input {
		display: block;
		width: 100%;
		margin-bottom: 4px;
		box-sizing: border-box;
	}

	.auth-input.invalid {
		box-shadow: inset 2px 2px 0 rgba(0, 0, 0, 0.12);
	}

	.auth-hint {
		margin: 4px 0 0;
		font-size: 13px;
		line-height: 1.35;
		color: #444;
	}

	.auth-content :global(.error-banner) {
		margin: 0 0 14px;
	}

	.auth-actions {
		display: flex;
		justify-content: flex-end;
		margin-top: 16px;
	}

	.auth-loading {
		display: flex;
		flex-direction: column;
		gap: 14px;
		text-align: center;
		padding: 28px 24px 32px;
		font-size: 16px;
		color: #444;
	}

	.auth-loading p {
		margin: 0;
	}

	/* Main app */
	.window {
		max-width: 1180px;
		margin: 16px auto 0;
		border: 2px solid #000;
		box-shadow: 2px 2px 0 rgba(0, 0, 0, 0.3), 0 10px 200px rgba(0, 0, 0, 0.6);
		background: #fff;
		display: flex;
		flex-direction: column;
		width: min(1180px, calc(100vw - 32px));
		height: calc(100dvh - 32px);
		max-height: calc(100dvh - 32px);
		box-sizing: border-box;
		overflow: hidden;
	}

	.window.auth-window {
		width: min(440px, 100%);
		max-width: 440px;
		height: auto;
		max-height: calc(100dvh - 32px);
		margin: 0;
		border: 2px solid #000;
		box-shadow: 2px 2px 0 rgba(0, 0, 0, 0.3), 0 10px 200px rgba(0, 0, 0, 0.6);
		overflow: auto;
	}

	.status-banner {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
		padding: 8px 10px;
		margin: 8px 8px 0;
		border: 1px solid #000;
		background: #f4f4f4;
		font-size: 15px;
		line-height: 1.35;
	}

	.status-dismiss {
		flex-shrink: 0;
		border: 1px solid #000;
		background: #fff;
		padding: 3px 10px;
		font: inherit;
		font-size: 13px;
		cursor: pointer;
	}

	.status-dismiss:focus-visible {
		outline: 1px dotted #000;
		outline-offset: 2px;
	}

	.password-form {
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-width: 0;
	}

	.password-intro {
		margin: 0 0 8px;
		font-size: 14px;
		line-height: 1.4;
		color: #333;
	}

	.dialog-error {
		margin: 0 0 10px;
		padding: 8px;
		background: #000;
		color: #fff;
		font-size: 14px;
		line-height: 1.35;
		overflow-wrap: anywhere;
	}

	.dialog-actions {
		display: flex;
		gap: 8px;
		justify-content: flex-end;
		margin-top: 12px;
		flex-wrap: wrap;
	}

	.content {
		padding: 0;
		flex: 1;
		display: flex;
		flex-direction: column;
		min-height: 0;
		overflow: hidden;
	}

	.toolbar {
		display: flex;
		gap: 8px;
		padding: 12px;
		align-items: center;
		flex-wrap: wrap;
	}

	.search-input {
		flex: 1;
		min-width: 200px;
	}

	.table-container {
		flex: 1;
		min-height: 0;
		display: flex;
		flex-direction: column;
		overflow: auto;
		border-top: 1px solid #000;
	}

	.table-container :global(th) {
		font-size: 18px !important;
		line-height: 1.4 !important;
	}

	.table-container :global(td) {
		font-size: 22px !important;
		line-height: 1.4 !important;
	}

	.footer-bar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
		padding: 10px 12px;
		border-top: 1px solid #000;
	}

	.pagination {
		display: flex;
		gap: 8px;
		align-items: center;
		justify-content: flex-start;
		padding: 0;
	}

	.page-info {
		font-size: 18px;
		line-height: 1;
		white-space: nowrap;
	}

	.footer-version {
		font-size: 14px;
		color: #888;
		white-space: nowrap;
	}
</style>
