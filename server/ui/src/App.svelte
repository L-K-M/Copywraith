<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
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
	import { describeError, isAbortError, isUnauthorized } from './lib/errors';
	import { createRequestGate } from './lib/requestGate';
	import { bearerPasswordProblem } from './lib/password';
	import type { EntryResponse, AuthStatusResponse } from './lib/types';
	import EntryRow from './lib/EntryRow.svelte';
	import EntryDetail from './lib/EntryDetail.svelte';

	const PAGE_SIZE = 50;

	// Auth state
	type AppScreen = 'loading' | 'unreachable' | 'setup' | 'unlock' | 'main';
	let screen: AppScreen = $state('loading');
	let authError = $state('');
	let authErrorField: 'password' | 'confirm' | null = $state(null);
	let authLoadTitle = $state("Can't Reach Server");
	let authLoadDetail = $state(
		'Copywraith could not reach the server. Check that it is running and that this device is connected to it.'
	);

	// Password form state
	let passwordInput = $state('');
	let passwordConfirm = $state('');
	let showPassword = $state(false);
	let isAuthLoading = $state(false);
	let passwordField: HTMLInputElement | undefined = $state();
	let confirmField: HTMLInputElement | undefined = $state();

	// Password change dialog
	let showChangePassword = $state(false);
	let currentPassword = $state('');
	let newPassword = $state('');
	let confirmNewPassword = $state('');
	let passwordChangeError = $state('');
	let passwordChangeErrorField: 'current' | 'new' | 'confirm' | null = $state(null);
	let passwordChangeBusy = $state(false);
	let currentPasswordField: HTMLInputElement | undefined = $state();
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
	let listAbort: AbortController | null = null;
	let deleteInFlight = $state(false);
	let displayedQueryKey = $state('');
	// Invalidated on Lock/session expiry so late action answers change nothing.
	const gate = createRequestGate();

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
		{ key: 'updated', label: 'Last changed', width: '190px' },
		{ key: 'actions', label: 'Actions', width: '132px' }
	];

	onMount(() => {
		void checkAuthStatus();
	});

	onDestroy(() => {
		if (debounceTimer) clearTimeout(debounceTimer);
		listAbort?.abort();
	});

	let hasActiveFilters = $derived(Boolean(searchQuery.trim() || typeFilter || starredOnly));

	function handleSessionExpired(message = 'Your session expired. Enter your password to continue.') {
		loadRequestId += 1;
		gate.invalidate();
		deleteInFlight = false;
		listAbort?.abort();
		listAbort = null;
		clearDialogState();
		screen = 'unlock';
		authError = message;
		authErrorField = null;
		resetAuthForm();
		entries = [];
		totalEntries = 0;
		hasMore = false;
		currentOffset = 0;
		isLoading = false;
	}

	async function checkAuthStatus() {
		screen = 'loading';
		authError = '';
		authErrorField = null;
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
		} catch (e: any) {
			const status = typeof e?.status === 'number' ? e.status : null;
			if (status !== null) {
				authLoadTitle = 'Server Error';
				authLoadDetail = `The server answered with an error (HTTP ${status}).`;
			} else if (typeof e?.message === 'string' && e.message.includes('unexpected response')) {
				authLoadTitle = 'Server Error';
				authLoadDetail = 'The server answered, but not like a Copywraith server. Check the address.';
			} else {
				authLoadTitle = "Can't Reach Server";
				authLoadDetail =
					'Copywraith could not reach the server. Check that it is running and that this device is connected to it.';
			}
			screen = 'unreachable';
		}
	}

	function resetAuthForm() {
		passwordInput = '';
		passwordConfirm = '';
		showPassword = false;
		authErrorField = null;
	}

	function clearDialogState() {
		// Dialog state belongs to the unlocked page; never let it survive a lock
		// or an expired session into the next unlock.
		detailEntry = null;
		pendingDeleteId = null;
		showChangePassword = false;
		currentPassword = '';
		newPassword = '';
		confirmNewPassword = '';
		passwordChangeError = '';
		passwordChangeErrorField = null;
		showPassword = false;
		statusMessage = '';
	}

	function focusFirstAuthError(field: HTMLInputElement | undefined) {
		field?.focus();
		field?.select();
	}

	function setAuthError(message: string, field: 'password' | 'confirm' | null = null) {
		authError = message;
		authErrorField = field;
	}

	async function handleSetup() {
		if (isAuthLoading) return;
		setAuthError('');
		if (passwordInput.length < 8) {
			setAuthError('Password must be at least 8 characters.', 'password');
			focusFirstAuthError(passwordField);
			return;
		}
		const problem = bearerPasswordProblem(passwordInput);
		if (problem) {
			setAuthError(problem, 'password');
			focusFirstAuthError(passwordField);
			return;
		}
		if (passwordInput !== passwordConfirm) {
			setAuthError('Passwords do not match.', 'confirm');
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
			setAuthError(e.message || 'Setup failed');
			focusFirstAuthError(passwordField);
		} finally {
			isAuthLoading = false;
		}
	}

	async function handleUnlock() {
		if (isAuthLoading) return;
		setAuthError('');
		if (!passwordInput) {
			setAuthError('Please enter your password.', 'password');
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
			const message = e.message || 'Unlock failed';
			const field = message === 'Incorrect password' ? 'password' : null;
			setAuthError(message, field);
			focusFirstAuthError(passwordField);
		} finally {
			isAuthLoading = false;
		}
	}

	function handleLock() {
		// Clear the browser state first, then ask the server to forget its key
		// with the header captured before the session was cleared. A slow or
		// unreachable server must not keep the clips on screen.
		const lockRequest = api.lockServer();
		handleSessionExpired('');
		void lockRequest.catch(() => {
			if (screen === 'unlock') {
				authError =
					'This browser session was locked, but the server did not confirm the lock. Unlock again when the server is reachable.';
			}
		});
	}

	function openChangePassword() {
		currentPassword = '';
		newPassword = '';
		confirmNewPassword = '';
		passwordChangeError = '';
		passwordChangeErrorField = null;
		showPassword = false;
		showChangePassword = true;
	}

	function closeChangePassword() {
		if (passwordChangeBusy) return;
		showChangePassword = false;
		currentPassword = '';
		newPassword = '';
		confirmNewPassword = '';
		passwordChangeError = '';
		passwordChangeErrorField = null;
		showPassword = false;
	}

	function setPasswordChangeError(
		message: string,
		field: 'current' | 'new' | 'confirm' | null = null
	) {
		passwordChangeError = message;
		passwordChangeErrorField = field;
	}

	function clearPasswordChangeError() {
		if (passwordChangeError) {
			passwordChangeError = '';
			passwordChangeErrorField = null;
		}
	}

	function focusPasswordField(field: 'current' | 'new' | 'confirm') {
		const element =
			field === 'current'
				? currentPasswordField
				: field === 'new'
					? newPasswordField
					: confirmNewPasswordField;
		element?.focus();
		element?.select();
	}

	async function handleChangePassword() {
		if (passwordChangeBusy) return;
		setPasswordChangeError('');
		if (!currentPassword) {
			setPasswordChangeError('Enter your current password.', 'current');
			focusPasswordField('current');
			return;
		}
		if (newPassword.length < 8) {
			setPasswordChangeError('Password must be at least 8 characters.', 'new');
			focusPasswordField('new');
			return;
		}
		const problem = bearerPasswordProblem(newPassword);
		if (problem) {
			setPasswordChangeError(problem, 'new');
			focusPasswordField('new');
			return;
		}
		if (newPassword !== confirmNewPassword) {
			setPasswordChangeError('Passwords do not match.', 'confirm');
			focusPasswordField('confirm');
			return;
		}
		const token = gate.token();
		passwordChangeBusy = true;
		try {
			await api.changePassword(currentPassword, newPassword);
			if (!gate.isCurrent(token)) return;
			showChangePassword = false;
			currentPassword = '';
			newPassword = '';
			confirmNewPassword = '';
			passwordChangeError = '';
			passwordChangeErrorField = null;
			showPassword = false;
			statusMessage = 'Password changed. Use the new password on your other devices.';
		} catch (e: any) {
			if (!gate.isCurrent(token)) return;
			if (isUnauthorized(e)) {
				showChangePassword = false;
				handleSessionExpired();
				return;
			}
			if (e instanceof TypeError) {
				setPasswordChangeError(`Could not change password: ${e.message || 'network error'}`);
				return;
			}
			// The server reports a wrong current password or another refusal
			// here; keep its message next to the current-password field.
			setPasswordChangeError(e.message || 'Could not change password.', 'current');
			focusPasswordField('current');
		} finally {
			passwordChangeBusy = false;
		}
	}

	async function loadEntries() {
		const requestId = ++loadRequestId;
		listAbort?.abort();
		const controller = new AbortController();
		listAbort = controller;
		const request = {
			offset: currentOffset,
			search: searchQuery.trim() || undefined,
			contentType: typeFilter || undefined,
			starredOnly: starredOnly || undefined
		};
		const queryKey = JSON.stringify([request.search ?? '', request.contentType ?? '', request.starredOnly ?? false]);
		isLoading = true;
		errorMessage = '';
		try {
			const data = await api.fetchEntries(
				{
					limit: PAGE_SIZE,
					offset: request.offset,
					search: request.search,
					content_type: request.contentType,
					starred_only: request.starredOnly
				},
				{ signal: controller.signal }
			);
			if (requestId !== loadRequestId) return;

			if (
				data.entries.length === 0 &&
				(request.offset > 0 && (data.total === 0 || request.offset >= data.total))
			) {
				currentOffset = data.total === 0 ? 0 : Math.floor((data.total - 1) / PAGE_SIZE) * PAGE_SIZE;
				void loadEntries();
				return;
			}

			entries = data.entries;
			totalEntries = data.total;
			hasMore = data.has_more;
			displayedQueryKey = queryKey;
			updateStats();
		} catch (e: any) {
			if (requestId !== loadRequestId) return;
			if (isAbortError(e)) return;
			if (isUnauthorized(e)) {
				handleSessionExpired();
				return;
			}
			if (queryKey !== displayedQueryKey) {
				// The failed request was for a different query, so the rows on screen
				// no longer belong to the search/filter; show the error state instead.
				entries = [];
				totalEntries = 0;
				hasMore = false;
			}
			errorMessage = describeError(e, "Couldn't load entries");
		} finally {
			if (listAbort === controller) listAbort = null;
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
		// Invalidate any in-flight response at once so an older query cannot
		// overwrite the rows while the next search is waiting to start.
		loadRequestId += 1;
		listAbort?.abort();
		listAbort = null;
		isLoading = false;
		currentOffset = 0;
		debounceTimer = setTimeout(() => {
			debounceTimer = null;
			void loadEntries();
		}, 150);
	}

	function handleFilterChange() {
		if (debounceTimer) clearTimeout(debounceTimer);
		debounceTimer = null;
		currentOffset = 0;
		void loadEntries();
	}

	function clearFilters() {
		if (debounceTimer) clearTimeout(debounceTimer);
		debounceTimer = null;
		searchQuery = '';
		typeFilter = '';
		starredOnly = false;
		currentOffset = 0;
		void loadEntries();
	}

	async function handleToggleStar(id: string, currentStarred: boolean) {
		const token = gate.token();
		try {
			await api.toggleStar(id, !currentStarred);
			if (!gate.isCurrent(token)) return;
			errorMessage = '';
			void loadEntries();
		} catch (e: any) {
			if (!gate.isCurrent(token)) return;
			if (isUnauthorized(e)) {
				handleSessionExpired();
				return;
			}
			errorMessage = describeError(e, "Couldn't update entry");
		}
	}

	async function handleView(id: string) {
		const token = gate.beginView();
		try {
			const entry = await api.fetchEntry(id);
			if (!gate.isCurrentView(token)) return;
			detailEntry = entry;
		} catch (e: any) {
			if (!gate.isCurrentView(token)) return;
			if (isUnauthorized(e)) {
				handleSessionExpired();
				return;
			}
			errorMessage = describeError(e, "Couldn't open entry");
		}
	}

	async function handleDownloadById(id: string) {
		const token = gate.token();
		try {
			const entry = await api.fetchEntry(id);
			if (!gate.isCurrent(token)) return;
			await triggerDownload(entry, token);
		} catch (e: any) {
			if (!gate.isCurrent(token)) return;
			if (isUnauthorized(e)) {
				handleSessionExpired();
				return;
			}
			errorMessage = describeError(e, "Couldn't download entry");
		}
	}

	async function handleDownloadEntry(entry: EntryResponse) {
		const token = gate.token();
		try {
			await triggerDownload(entry, token);
		} catch (e: any) {
			if (!gate.isCurrent(token)) return;
			if (isUnauthorized(e)) {
				handleSessionExpired();
				return;
			}
			errorMessage = describeError(e, "Couldn't download entry");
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

	async function triggerDownload(entry: EntryResponse, token = gate.token()) {
		if (!gate.isCurrent(token)) return;
		if (entry.content_type === 'image' && entry.blob_url) {
			const blob = await api.fetchBlob(entry.blob_url);
			if (!gate.isCurrent(token)) return;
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
		if (!pendingDeleteId || deleteInFlight) return;
		const id = pendingDeleteId;
		const token = gate.token();
		deleteInFlight = true;
		try {
			await api.deleteEntry(id);
			if (!gate.isCurrent(token)) return;
			pendingDeleteId = null;
			if (entries.length === 1 && currentOffset > 0) {
				currentOffset = Math.max(0, currentOffset - PAGE_SIZE);
			}
			void loadEntries();
		} catch (e: any) {
			if (!gate.isCurrent(token)) return;
			pendingDeleteId = null;
			if (isUnauthorized(e)) {
				handleSessionExpired();
				return;
			}
			errorMessage = describeError(e, "Couldn't delete entry");
		} finally {
			if (gate.isCurrent(token)) deleteInFlight = false;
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
					<h2 class="auth-heading">{authLoadTitle}</h2>
					<p class="auth-description">{authLoadDetail}</p>
					<div class="auth-actions">
						<Button onclick={checkAuthStatus}>Try Again</Button>
					</div>
				</div>
			{:else if screen === 'setup'}
				<TitleBar title="Copywraith Setup" />
				{#if authError}
					<div id="auth-error" class="auth-banner">
						<ErrorBanner
							message={authError}
							onclose={() => {
								authError = '';
								authErrorField = null;
							}}
						/>
					</div>
				{/if}
				<form class="auth-content" onsubmit={(e) => { e.preventDefault(); void handleSetup(); }} novalidate>
					<h2 class="auth-heading">Create Password</h2>
					<p class="auth-description">
						Set a password to protect clipboard data. Entries stored on this server are
						encrypted with this password.
					</p>
					<div class="auth-field">
						<label class="auth-label" for="setup-password">Password</label>
						<!-- svelte-ignore a11y_autofocus -->
						<input
							id="setup-password"
							name="new-password"
							class={authErrorField === 'password' && authError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={passwordInput}
							bind:this={passwordField}
							autocomplete="new-password"
							aria-describedby={authErrorField === 'password' && authError ? 'setup-password-hint auth-error' : 'setup-password-hint'}
							aria-invalid={authErrorField === 'password' && authError ? 'true' : undefined}
							autofocus
						/>
						<p id="setup-password-hint" class="auth-hint">
							At least 8 characters. A to Z, digits, punctuation and spaces; no accents or
							umlauts.
						</p>
					</div>
					<div class="auth-field">
						<label class="auth-label" for="setup-confirm">Confirm password</label>
						<input
							id="setup-confirm"
							name="confirm-password"
							class={authErrorField === 'confirm' && authError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={passwordConfirm}
							bind:this={confirmField}
							autocomplete="new-password"
							aria-describedby={authErrorField === 'confirm' && authError ? 'auth-error' : undefined}
							aria-invalid={authErrorField === 'confirm' && authError ? 'true' : undefined}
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
				{#if authError}
					<div id="auth-error" class="auth-banner">
						<ErrorBanner
							message={authError}
							onclose={() => {
								authError = '';
								authErrorField = null;
							}}
						/>
					</div>
				{/if}
				<form class="auth-content" onsubmit={(e) => { e.preventDefault(); void handleUnlock(); }} novalidate>
					<h2 class="auth-heading">Unlock Server</h2>
					<p class="auth-description">
						Enter your password to access clipboard history.
					</p>
					<div class="auth-field">
						<label class="auth-label" for="unlock-password">Password</label>
						<!-- svelte-ignore a11y_autofocus -->
						<input
							id="unlock-password"
							name="password"
							class={authErrorField === 'password' && authError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={passwordInput}
							bind:this={passwordField}
							autocomplete="current-password"
							aria-describedby={authErrorField === 'password' && authError ? 'auth-error' : undefined}
							aria-invalid={authErrorField === 'password' && authError ? 'true' : undefined}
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
					aria-label="Search entries"
					bind:value={searchQuery}
					oninput={debouncedSearch}
				/>
				<label class="visually-hidden" for="type-filter">Filter by type</label>
				<Dropdown
					id="type-filter"
					title="Filter by type"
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
					<Button onclick={handleLock}>Lock</Button>
				{/if}
			</div>

			<div class="table-container">
				{#if isLoading && entries.length > 0}
					<div class="load-strip">
						<ProgressBar indeterminate height={6} ariaLabel="Loading entries" />
					</div>
				{/if}
				<DataTable {columns} loading={isLoading && entries.length === 0} loadingText="Loading entries..." empty={false}>
					{#each entries as entry (entry.id)}
						<EntryRow
							{entry}
							onstar={handleToggleStar}
							onview={handleView}
							ondownload={handleDownloadById}
							ondelete={handleAskDelete}
						/>
					{/each}
					{#if !isLoading && entries.length === 0}
						<tr class="state-row">
							<td colspan={columns.length}>
								{#if errorMessage}
									<p>The entries could not be loaded.</p>
									<Button onclick={loadEntries}>Try again</Button>
								{:else if hasActiveFilters}
									<p>No entries match these filters.</p>
									<Button onclick={clearFilters}>Clear filters</Button>
								{:else}
									<p>No clipboard entries yet. Copy something on a connected device and it will appear here.</p>
								{/if}
							</td>
						</tr>
					{/if}
				</DataTable>
			</div>

			<div class="footer-bar">
				<div class="pagination">
					<Button onclick={prevPage} disabled={isLoading || currentOffset === 0 || totalEntries === 0}
						>&lt; Prev</Button
					>
					<span class="page-info" role="status" aria-live="polite">
						{#if totalEntries === 0}
							0 entries
						{:else}
							{currentOffset + 1}-{Math.min(currentOffset + PAGE_SIZE, totalEntries)} of {totalEntries}
						{/if}
					</span>
					<Button onclick={nextPage} disabled={isLoading || !hasMore || totalEntries === 0}>Next &gt;</Button>
				</div>
				<div class="footer-meta">
					{#if api.getSessionPassword()}
						<Button onclick={openChangePassword}>Change Password</Button>
					{/if}
					<span class="footer-version">{statsVersion}</span>
				</div>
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
			<div class="s7-root password-dialog">
				<form class="password-form" onsubmit={(e) => { e.preventDefault(); void handleChangePassword(); }} novalidate>
					<p class="password-intro">
						Your clips stay as they are. Every device that syncs with this server needs the new
						password.
					</p>
					{#if passwordChangeError}
						<div id="change-password-error" class="dialog-error" role="alert">{passwordChangeError}</div>
					{/if}
					<div class="auth-field">
						<label class="auth-label" for="change-current-password">Current password</label>
						<!-- svelte-ignore a11y_autofocus -->
						<input
							id="change-current-password"
							name="current-password"
							class={passwordChangeErrorField === 'current' && passwordChangeError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={currentPassword}
							bind:this={currentPasswordField}
							autocomplete="current-password"
							oninput={clearPasswordChangeError}
							aria-describedby={passwordChangeErrorField === 'current' && passwordChangeError ? 'change-password-error' : undefined}
							aria-invalid={passwordChangeErrorField === 'current' && passwordChangeError ? 'true' : undefined}
							autofocus
						/>
					</div>
					<div class="auth-field">
						<label class="auth-label" for="change-new-password">New password</label>
						<input
							id="change-new-password"
							name="new-password"
							class={passwordChangeErrorField === 'new' && passwordChangeError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={newPassword}
							bind:this={newPasswordField}
							autocomplete="new-password"
							oninput={clearPasswordChangeError}
							aria-describedby={passwordChangeErrorField === 'new' && passwordChangeError ? 'change-new-password-hint change-password-error' : 'change-new-password-hint'}
							aria-invalid={passwordChangeErrorField === 'new' && passwordChangeError ? 'true' : undefined}
						/>
						<p id="change-new-password-hint" class="auth-hint">
							At least 8 characters. A to Z, digits, punctuation and spaces; no accents or
							umlauts.
						</p>
					</div>
					<div class="auth-field">
						<label class="auth-label" for="change-confirm-password">Confirm new password</label>
						<input
							id="change-confirm-password"
							name="confirm-password"
							class={passwordChangeErrorField === 'confirm' && passwordChangeError ? 's7-input auth-input invalid' : 's7-input auth-input'}
							type={showPassword ? 'text' : 'password'}
							bind:value={confirmNewPassword}
							bind:this={confirmNewPasswordField}
							autocomplete="new-password"
							oninput={clearPasswordChangeError}
							aria-describedby={passwordChangeErrorField === 'confirm' && passwordChangeError ? 'change-password-error' : undefined}
							aria-invalid={passwordChangeErrorField === 'confirm' && passwordChangeError ? 'true' : undefined}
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
			</div>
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
		font-size: 18px;
		color: #333;
		line-height: 1.4;
	}

	.auth-field {
		margin-bottom: 14px;
	}

	.auth-label {
		display: block;
		font-size: 18px;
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
		border: 2px solid #000;
		padding: 3px 5px;
	}

	.auth-input:focus {
		outline: 1px dotted #000;
		outline-offset: -4px;
	}

	.auth-hint {
		margin: 4px 0 0;
		font-size: 16px;
		line-height: 1.35;
		color: #333;
	}

	.auth-banner {
		padding: 16px 28px 0;
	}

	.auth-banner :global(.error-banner) {
		margin: 0;
	}

	.auth-banner + .auth-content {
		padding-top: 16px;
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

	.password-dialog {
		width: 100%;
	}

	.password-form {
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-width: 0;
	}

	.password-intro {
		margin: 0 0 12px;
		font-size: 18px;
		line-height: 1.4;
		color: #222;
	}

	.dialog-error {
		margin: 0 0 10px;
		padding: 8px;
		background: #000;
		color: #fff;
		font-size: 16px;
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
		position: relative;
		flex: 1;
		min-height: 0;
		display: flex;
		flex-direction: column;
		overflow: auto;
		border-top: 1px solid #000;
	}

	.load-strip {
		position: absolute;
		top: 0;
		left: 0;
		right: 0;
		z-index: 6;
		pointer-events: none;
	}

	.table-container :global(tr.state-row td) {
		text-align: center !important;
		white-space: normal !important;
		padding: 26px 16px !important;
		color: #333;
		font-size: 16px !important;
		line-height: 1.4 !important;
	}

	.table-container :global(tr.state-row p) {
		margin: 0 0 12px;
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
		flex-wrap: wrap;
		gap: 6px 12px;
		padding: 10px 12px;
		border-top: 1px solid #000;
	}

	.footer-meta {
		display: flex;
		align-items: center;
		justify-content: flex-end;
		flex-wrap: wrap;
		gap: 8px;
		margin-left: auto;
	}

	.footer-meta :global(.sys7-btn) {
		padding: 4px 10px 3px;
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
		color: #444;
		white-space: nowrap;
	}

	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		padding: 0;
		margin: -1px;
		overflow: hidden;
		clip: rect(0, 0, 0, 0);
		white-space: nowrap;
		border: 0;
	}

	@media (max-width: 720px) {
		.toolbar {
			display: flex;
			flex-wrap: wrap;
			gap: 8px 6px;
			padding: 10px;
			align-items: center;
		}

		.search-input {
			flex: 1 0 100%;
			min-width: 0;
			width: 100%;
			min-height: 44px;
			font-size: 18px !important;
			box-sizing: border-box;
		}

		.toolbar :global(.sys7-dropdown) {
			flex: 1 1 120px;
			min-width: 0;
			max-width: 180px;
		}

		.toolbar :global(.sys7-dropdown select) {
			min-height: 42px;
			font-size: 16px !important;
		}

		.toolbar :global(.sys7-checkbox) {
			min-height: 44px;
			flex: 1 1 auto;
			font-size: 16px !important;
		}

		.toolbar :global(.sys7-checkbox .label-text) {
			font-size: 16px !important;
		}

		.toolbar :global(.sys7-btn) {
			min-height: 44px;
			flex: 0 1 auto;
			padding: 4px 10px 3px;
			font-size: 16px !important;
		}

		.table-container {
			border-top: 1px solid #000;
		}

		/* The fixed five-column table collapses Content to zero width on phones.
		   Below 720 px rows become two-line cards: star, type and last-used date
		   on the first line, preview and actions on the second. */
		.table-container :global(.s7-data-table-header-container),
		.table-container :global(colgroup) {
			display: none;
		}

		.table-container :global(.s7-data-table-root),
		.table-container :global(.s7-data-table-body-container),
		.table-container :global(table.s7-data-table-table),
		.table-container :global(tbody) {
			display: block;
			width: 100%;
			table-layout: auto;
		}

		.table-container :global(.s7-data-table-body-container) {
			border-top: none;
			margin-top: 0;
			overflow-x: hidden;
		}

		.table-container :global(tr.entry-row) {
			display: grid;
			grid-template-columns: 44px 34px minmax(0, 1fr) auto;
			grid-template-areas:
				'star type date date'
				'content content content actions';
			align-items: center;
			border-bottom: 1px solid #000;
		}

		.table-container :global(tr.entry-row:last-child) {
			border-bottom: none;
		}

		.table-container :global(tr.entry-row td) {
			border-bottom: none;
			padding: 0 !important;
			font-size: 18px !important;
			line-height: 1.35 !important;
		}

		.table-container :global(tr.entry-row .col-star) {
			grid-area: star;
			width: auto;
			display: flex;
			align-items: center;
			justify-content: center;
			min-height: 44px;
		}

		.table-container :global(tr.entry-row .star-btn) {
			min-width: 44px;
			min-height: 44px;
			display: inline-flex;
			align-items: center;
			justify-content: center;
			padding: 0;
		}

		.table-container :global(tr.entry-row .col-type) {
			grid-area: type;
			width: auto;
			display: flex;
			align-items: center;
			justify-content: center;
			min-height: 44px;
		}

		.table-container :global(tr.entry-row .type-icon-wrap) {
			top: 0;
		}

		.table-container :global(tr.entry-row .col-date) {
			grid-area: date;
			width: auto;
			align-self: center;
			justify-self: end;
			padding-right: 10px !important;
			font-size: 13px !important;
			line-height: 1.2 !important;
			color: #444;
		}

		.table-container :global(tr.entry-row .col-content) {
			grid-area: content;
			max-width: none;
			min-width: 0;
			padding: 0 8px 8px 4px !important;
		}

		.table-container :global(tr.entry-row .preview) {
			max-width: none;
			max-height: none;
			white-space: normal;
			display: -webkit-box;
			-webkit-box-orient: vertical;
			-webkit-line-clamp: 2;
			line-clamp: 2;
			overflow: hidden;
			text-overflow: ellipsis;
			width: 100%;
		}

		.table-container :global(tr.entry-row .img-preview) {
			max-width: 100%;
			max-height: 72px;
		}

		.table-container :global(tr.entry-row .col-actions) {
			grid-area: actions;
			width: auto;
			justify-self: end;
			padding: 0 4px 4px 0 !important;
		}

		.table-container :global(tr.entry-row .action-group) {
			gap: 0;
		}

		.table-container :global(tr.entry-row .action-btn) {
			min-width: 40px;
			min-height: 40px;
			width: 40px;
			height: 40px;
		}

		.table-container :global(.s7-data-table-placeholder) {
			padding: 22px 12px !important;
			font-size: 16px !important;
		}

		.footer-bar {
			flex-wrap: wrap;
			row-gap: 6px;
			gap: 6px 10px;
			padding: 8px 10px;
		}

		.pagination {
			flex: 1 1 auto;
			flex-wrap: wrap;
			row-gap: 6px;
			gap: 6px 8px;
			justify-content: flex-start;
		}

		.pagination :global(.sys7-btn) {
			min-height: 44px;
			padding: 4px 10px 3px;
			white-space: nowrap;
		}

		.page-info {
			font-size: 15px;
		}

		.footer-version {
			font-size: 12px;
			margin-left: auto;
		}
	}
	/* A small desktop window has little height to spare; phones keep their
	   touch target sizes even in landscape. */
	@media (max-width: 720px) and (max-height: 480px) and (pointer: fine) {
		.toolbar {
			gap: 4px;
			padding: 6px 8px;
		}

		.search-input {
			min-height: 30px;
			font-size: 15px !important;
		}

		.toolbar :global(.sys7-dropdown select) {
			min-height: 28px;
			font-size: 14px !important;
		}

		.toolbar :global(.sys7-checkbox),
		.toolbar :global(.sys7-checkbox .label-text) {
			min-height: 28px;
			font-size: 14px !important;
		}

		.toolbar :global(.sys7-btn) {
			min-height: 28px;
			padding: 2px 8px;
			font-size: 14px !important;
		}

		.footer-bar {
			padding: 4px 8px;
			gap: 4px 8px;
		}

		.pagination {
			gap: 4px 8px;
		}

		.pagination :global(.sys7-btn) {
			min-height: 28px;
			padding: 2px 8px;
		}

		.page-info {
			font-size: 14px;
		}

		.table-container :global(tr.entry-row) {
			grid-template-columns: 38px 30px minmax(0, 1fr) auto;
		}

		.table-container :global(tr.entry-row .col-star),
		.table-container :global(tr.entry-row .col-type) {
			min-height: 34px;
		}

		.table-container :global(tr.entry-row .star-btn) {
			min-width: 34px;
			min-height: 34px;
		}

		.table-container :global(tr.entry-row .action-btn) {
			min-width: 32px;
			min-height: 32px;
			width: 32px;
			height: 32px;
		}

		.table-container :global(tr.entry-row) {
			grid-template-areas:
				'star type date date'
				'content content content actions';
		}
	}
</style>
