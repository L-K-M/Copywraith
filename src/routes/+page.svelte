<script lang="ts">
	import { onMount, onDestroy, tick } from 'svelte';
	import { getCurrentWindow } from '@tauri-apps/api/window';
	import { onBackButtonPress } from '@tauri-apps/api/app';
	import { listen, type UnlistenFn } from '@tauri-apps/api/event';
	import { TitleBar, Notification, ErrorBanner, ModalDialog, ProgressBar, Button } from '@lkmc/system7-ui';
	import { WindowManager, WindowActivitySource } from '#lib/windowManager.ts';
	import { windowFocused } from '#lib/util/windowState.ts';
	import { notifications } from '#lib/util/notifications.ts';
	import { platform, isMobile } from '#lib/util/platform.ts';
	import {
		setSyncEndpointStatus,
		type SyncEndpointStatusInput
	} from '#lib/util/syncStatusStore.ts';
	import {
		loadEntries,
		moveSelection,
		pasteSelectedEntry,
		selectFirstEntry,
		entries,
		starredOnly,
		filterText,
		selectedEntry,
		selectEdge,
		pasteEntryAt,
		pasteEntryPlaintext,
		toggleStar,
		deleteEntry,
		resetSearchForPopup
	} from '#lib/util/clipboardStore.ts';
	import {
		isModKey,
		resolveShortcut,
		isArrowKeyControl,
		isInteractiveControl,
		isTextEditingTarget,
		isTypeToFilterKey,
		type ShortcutAction
	} from '#lib/util/keyboard.ts';
	import { resolveBackAction } from '#lib/util/androidBack.ts';
	import {
		nextMobileRefreshFinishedAt,
		planMobileRefresh,
		type MobileRefreshSource
	} from '#lib/util/mobileRefresh.ts';
	import { notify } from '#lib/util/notifications.ts';
	import { summarizeShareImport } from '#lib/util/shareImport.ts';
	import { TauriService } from '#lib/tauri.ts';

	import FilterBar from '#lib/components/FilterBar.svelte';
	import EntryList from '#lib/components/EntryList.svelte';
	import EntryPreview from '#lib/components/EntryPreview.svelte';
	import StatusBar from '#lib/components/StatusBar.svelte';
	import UndoDeleteBar from '#lib/components/UndoDeleteBar.svelte';
	import SettingsDialog from '#lib/components/SettingsDialog.svelte';
	import ShortcutsDialog from '#lib/components/ShortcutsDialog.svelte';

	const appWindow = getCurrentWindow();
	const windowManager = new WindowManager();
	type ProgressTone = 'normal' | 'success' | 'error';

	let isWindowShaded = $state(false);
	// While Cmd (macOS) or Ctrl is held, the first rows show their quick-paste digit.
	let quickKeysVisible = $state(false);
	let showSettings = $state(false);
	let showShortcuts = $state(false);
	let syncDetailsOpen = $state(false);
	let errorMessage = $state('');
	let filterBar: FilterBar | undefined = $state();
	let settingsDialog: SettingsDialog | undefined = $state();
	let previewEntryId: string | null = $state(null);
	let previewEntry = $derived(
		previewEntryId ? $entries.find((entry) => entry.id === previewEntryId) ?? null : null
	);
	let shareProgressVisible = $state(false);
	let shareProgressValue = $state(0);
	let shareProgressTitle = $state('Importing Shared Items');
	let shareProgressMessage = $state('Preparing Android share import...');
	let shareProgressDetail = $state('');
	let shareProgressAwaitingAck = $state(false);
	let shareDialogElement: HTMLDivElement | undefined = $state();
	let mobileSyncProgressVisible = $state(false);
	let mobileSyncProgressValue = $state(0);
	let mobileSyncProgressLabel = $state('Preparing sync...');
	let mobileSyncProgressDetail = $state('');
	let mobileSyncProgressTone: ProgressTone = $state('normal');

	const AUTO_HIDE_DELAY_MS = 500;
	let autoHideTimer: ReturnType<typeof setTimeout> | null = null;

	// Unlisten functions for cleanup
	let destroyed = false;
	let unlistenActivity: UnlistenFn;
	let unlistenFocus: UnlistenFn;
	let unlistenClipboardUpdated: UnlistenFn;
	let unlistenClipboardReordered: UnlistenFn;
	let unlistenPopupShow: UnlistenFn;
	let unlistenSyncEndpointStatus: UnlistenFn;
	let unlistenPasteFailed: UnlistenFn;
	let unlistenShizukuClipboardStaged: { unregister: () => Promise<void> } | undefined;
	let mobileRefreshInFlight = false;
	let pendingShizukuRefresh = false;
	let lastMobileRefreshFinishedAt: number | null = null;
	let shareProgressHideTimer: ReturnType<typeof setTimeout> | null = null;
	let mobileSyncProgressHideTimer: ReturnType<typeof setTimeout> | null = null;

	onMount(async () => {
		// The root layout resolves the platform before the page mounts so the
		// first frame is already the right shell. Query it here only when the
		// layout load did not run (or failed).
		let detectedPlatform = $platform;
		if (!detectedPlatform) {
			try {
				detectedPlatform = await TauriService.getPlatform();
				platform.set(detectedPlatform);
			} catch {
				platform.set('');
			}
		}

		if (destroyed) return;
		const mobile = detectedPlatform === 'android' || detectedPlatform === 'ios';

		// The desktop popup starts hidden, so that it is never an empty window:
		// a start that wants it shows it once it is drawn.
		if (!mobile) {
			void TauriService.popupReady().catch((e) => {
				console.debug('The backend did not take the popup-ready notice:', e);
			});
		}

		// Native move grabs must neither dim nor dismiss the desktop popup.
		if (!mobile) {
			unlistenActivity = windowManager.subscribeActivity((active, source) => {
				windowFocused.set(active);
				// Startup initializes styling; only deactivation events dismiss the popup.
				if (source === WindowActivitySource.Snapshot) return;

				if (autoHideTimer) {
					clearTimeout(autoHideTimer);
					autoHideTimer = null;
				}

				if (active) return;

				autoHideTimer = setTimeout(() => {
					autoHideTimer = null;
					windowManager.close();
				}, AUTO_HIDE_DELAY_MS);
			});
		}

		try {
			unlistenSyncEndpointStatus = await listen<SyncEndpointStatusInput>(
				'sync-endpoint-status',
				(event) => setSyncEndpointStatus(event.payload)
			);
		} catch (e) {
			console.error('Failed to listen for sync endpoint status:', e);
		}

		// Load cached entries immediately, then refresh mobile from clipboard/server.
		void loadEntries();

		if (mobile) {
			void refreshMobileEntries('App opened on mobile.', 'open');
		}

		if (detectedPlatform === 'android') {
			try {
				unlistenShizukuClipboardStaged = await TauriService.onShizukuClipboardStaged(() => {
					void refreshMobileEntries('Shizuku captured Android clipboard.', 'shizuku');
				});
			} catch (e) {
				console.debug('Shizuku clipboard listener events unavailable:', e);
			}
		}

		// Keep mobile on focus events: Android's focus snapshot getter is a stub.
		if (mobile) {
			const stop = await appWindow.onFocusChanged(({ payload: focused }) => {
				windowFocused.set(focused);
				if (focused) void refreshMobileEntries('App resumed on mobile.', 'focus');
			});
			if (destroyed) stop();
			else unlistenFocus = stop;
		}

		// Listen for clipboard changes from the Rust backend
		unlistenClipboardUpdated = await listen('clipboard-updated', () => {
			loadEntries();
		});

		unlistenClipboardReordered = await listen('clipboard-reordered', () => {
			loadEntries();
		});

		// Desktop-only: Listen for popup show event to set starred filter mode
		if (!mobile) {
			unlistenPopupShow = await listen<boolean>('popup-show', (event) => {
				quickKeysVisible = false;
				resetSearchForPopup(event.payload);
				selectFirstEntry({ forceReselect: true });
				loadEntries({ forceSelectFirst: true });
				// Auto-focus the filter field
				setTimeout(() => {
					filterBar?.focus();
				}, 50);
			});
		}

		// Desktop: show user-visible feedback when paste simulation fails
		// (e.g. missing Accessibility permission).
		if (!mobile) {
			unlistenPasteFailed = await listen<string>('paste-failed', (event) => {
				notify('error', event.payload, 6000);
			});
		}

		// Clipboard monitoring is started from the Rust backend via
		// Clipboard::start_monitor() on desktop, so no need to call startListening() here.
	});

	onDestroy(() => {
		destroyed = true;
		unlistenActivity?.();

		if (autoHideTimer) {
			clearTimeout(autoHideTimer);
			autoHideTimer = null;
		}
		if (shareProgressHideTimer) {
			clearTimeout(shareProgressHideTimer);
			shareProgressHideTimer = null;
		}
		if (mobileSyncProgressHideTimer) {
			clearTimeout(mobileSyncProgressHideTimer);
			mobileSyncProgressHideTimer = null;
		}
		unlistenFocus?.();
		unlistenClipboardUpdated?.();
		unlistenClipboardReordered?.();
		unlistenPopupShow?.();
		unlistenSyncEndpointStatus?.();
		unlistenPasteFailed?.();
		void unlistenShizukuClipboardStaged?.unregister();
	});

	function handleWindowClose() {
		windowManager.close();
	}

	async function handleWindowShade() {
		isWindowShaded = await windowManager.toggleShade();
	}

	/*
	 * Android's back button closes the open dialog instead of backgrounding the
	 * app with the dialog still there. Registering the listener takes over the
	 * system default, so it only lives while a dialog is open; otherwise the
	 * normal back behaviour stays in place.
	 */
	$effect(() => {
		if ($platform !== 'android') return;
		if (!shareProgressAwaitingAck && !previewEntry && !showSettings && !syncDetailsOpen) return;

		let cancelled = false;
		let listener: { unregister: () => Promise<void> } | undefined;

		void onBackButtonPress(() => handleAndroidBack())
			.then((registered) => {
				if (cancelled) {
					void registered.unregister();
					return;
				}
				listener = registered;
			})
			.catch((e) => {
				console.debug('Android back button listener unavailable:', e);
			});

		return () => {
			cancelled = true;
			void listener?.unregister();
		};
	});

	function handleAndroidBack() {
		const action = resolveBackAction({
			shareResultOpen: shareProgressAwaitingAck,
			previewOpen: previewEntry !== null,
			settingsOpen: showSettings,
			syncDetailsOpen
		});

		if (action === 'close-share-result') closeShareProgress();
		else if (action === 'close-preview') previewEntryId = null;
		else if (action === 'close-settings') {
			// The graveyard and the cleanup question lie on top of Settings.
			if (!settingsDialog?.closeNestedDialog()) showSettings = false;
		}
		else if (action === 'close-sync-details') syncDetailsOpen = false;
	}

	function handleWindowDrag(e: MouseEvent | TouchEvent) {
		windowManager.startDragging();
	}

	function handleWindowResize(direction: Parameters<WindowManager['startResizeDragging']>[0]) {
		void windowManager.startResizeDragging(direction);
	}

	function handleSettingsOpen() {
		showSettings = true;
	}

	async function refreshMobileEntries(
		reason = 'Manual mobile refresh.',
		source: MobileRefreshSource = 'focus'
	) {
		const refreshPlan = planMobileRefresh(source, {
			inFlight: mobileRefreshInFlight,
			lastFinishedAt: lastMobileRefreshFinishedAt,
			now: Date.now()
		});
		if (refreshPlan === 'skip') {
			// The staged batch may have arrived after this pass checked for shares.
			if (source === 'shizuku') pendingShizukuRefresh = true;
			return;
		}
		mobileRefreshInFlight = true;
		const syncWithServer = refreshPlan === 'full';
		let hadWarning = false;
		let progressShown = false;
		let syncEndpointState: string | null = null;
		if (syncWithServer) {
			const configuredEndpoint = await getConfiguredSyncEndpoint();
			showMobileSyncProgress('Preparing mobile sync...', 5, reason);
			progressShown = true;
			setSyncEndpointStatus({
				state: 'checking',
				role: configuredEndpoint.role,
				url: configuredEndpoint.url,
				message: `${reason} Refreshing clipboard and contacting the sync server.`
			});
		}


		if ($platform === 'android') {
			try {
				const pendingShares = await withTimeout(
					TauriService.hasPendingShares(),
					5000,
					'Android shared-item check did not respond within 5 seconds.'
				);

				if (pendingShares.pending) {
					showShareProgress(
						'Importing Shared Items',
						pendingShares.staged
							? 'Reading the current Android share-sheet payload.'
							: 'Reading staged Android share-sheet payloads.',
						10
					);

					let keepShareOpen = false;
					try {
						updateShareProgress('Importing Shared Items', 'Saving shared items locally.', 45);
						const shareResult = await withTimeout(
							TauriService.importPendingShares(),
							10000,
							'Android shared-item import did not respond within 10 seconds.'
						);
						const summary = summarizeShareImport(shareResult);
						keepShareOpen = summary.keepOpen;
						if (shareResult.imported > 0) {
							updateShareProgress(
								'Updating List',
								`Imported ${shareResult.imported} shared item${shareResult.imported === 1 ? '' : 's'} locally.`,
								80
							);
							await loadEntries();
							if (summary.notify) notify('success', summary.notify);
						}
						if ((shareResult.rejected?.length ?? 0) > 0) {
							hadWarning = true;
						}
						updateShareProgress(summary.title, summary.message, 100, summary.detail);
					} catch (e) {
						hadWarning = true;
						keepShareOpen = true;
						console.error('Failed to import Android shared items:', e);
						updateShareProgress('Share Import Failed', 'Could not import shared items.', 100, String(e));
					} finally {
						if (keepShareOpen) {
							shareProgressAwaitingAck = true;
						} else {
							scheduleShareProgressHide();
						}
					}
				}
			} catch (e) {
				hadWarning = true;
				console.error('Failed to check Android shared items:', e);
			}
		}

		if (syncWithServer) {
			updateMobileSyncProgress('Capturing clipboard...', 30, 'Checking the current mobile clipboard.');
		}
		try {
			const captured = await withTimeout(
				TauriService.captureClipboard(),
				5000,
				'Clipboard capture did not respond within 5 seconds.'
			);
			if (captured) {
				if (syncWithServer) {
					updateMobileSyncProgress('Clipboard captured locally.', 45, 'Updating local history before server sync.');
				} else {
					progressShown = true;
					showMobileSyncProgress('Clipboard captured locally.', 45, 'Updating local history.');
				}
				await loadEntries();
			} else if (syncWithServer) {
				updateMobileSyncProgress('Clipboard capture complete.', 45);
			}
		} catch (e) {
			hadWarning = true;
			progressShown = true;
			console.error('Failed to capture clipboard:', e);
			if (syncWithServer) {
				updateMobileSyncProgress('Clipboard capture failed.', 45, String(e), 'error');
			} else {
				showMobileSyncProgress('Clipboard capture failed.', 45, String(e), 'error');
			}
		}

		if (syncWithServer) {
			try {
				updateMobileSyncProgress('Syncing with server...', 65, 'Uploading local entries and pulling server changes.');
				const result = await TauriService.refreshSync();
				syncEndpointState = result.endpoint_status.state;
				setSyncEndpointStatus(result.endpoint_status);
				// The backend reports failures as a status, not an exception.
				if (result.endpoint_status.state === 'disabled') {
					updateMobileSyncProgress('Sync is disabled. Configure a server in Settings.', 85);
				} else if (result.endpoint_status.state !== 'online') {
					hadWarning = true;
					updateMobileSyncProgress(
						'Server sync did not complete.',
						85,
						result.endpoint_status.message ?? '',
						'error'
					);
				} else {
					updateMobileSyncProgress(
						result.pulled > 0
							? `Pulled ${result.pulled} server entr${result.pulled === 1 ? 'y' : 'ies'}.`
							: 'Server sync complete.',
						85
					);
				}
			} catch (e) {
				hadWarning = true;
				console.error('Failed to sync entries:', e);
				updateMobileSyncProgress('Server sync failed.', 85, String(e), 'error');
			}
		}

		try {
			if (syncWithServer) {
				updateMobileSyncProgress('Reloading history...', 92, 'Refreshing local clipboard history.');
			}
			await loadEntries();
			if (syncWithServer || progressShown || hadWarning) {
				const label = hadWarning ? 'Refresh finished with warnings.' : 'Clipboard history is up to date.';
				const detail = hadWarning ? 'Open Sync Details if entries are missing.' : '';
				const tone = hadWarning ? 'error' : 'success';
				if (progressShown || syncWithServer) {
					updateMobileSyncProgress(label, 100, detail, tone);
				} else {
					progressShown = true;
					showMobileSyncProgress(label, 100, detail, tone);
				}
			}
		} catch (e) {
			progressShown = true;
			console.error('Failed to reload clipboard history:', e);
			if (syncWithServer) {
				updateMobileSyncProgress('List refresh failed.', 100, String(e), 'error');
			} else {
				showMobileSyncProgress('List refresh failed.', 100, String(e), 'error');
			}
		} finally {
			mobileRefreshInFlight = false;
			if (pendingShizukuRefresh && !destroyed) {
				pendingShizukuRefresh = false;
				queueMicrotask(() => void refreshMobileEntries('Importing staged clips.', 'shizuku'));
			}
			lastMobileRefreshFinishedAt = nextMobileRefreshFinishedAt(
				lastMobileRefreshFinishedAt,
				refreshPlan,
				syncEndpointState,
				Date.now()
			);
			if (progressShown) {
				scheduleMobileSyncProgressHide();
			}
		}
	}

	function showShareProgress(title: string, message: string, value: number, detail = '') {
		if (shareProgressHideTimer) {
			clearTimeout(shareProgressHideTimer);
			shareProgressHideTimer = null;
		}
		shareProgressVisible = true;
		shareProgressAwaitingAck = false;
		updateShareProgress(title, message, value, detail);
	}

	function closeShareProgress() {
		if (shareProgressHideTimer) {
			clearTimeout(shareProgressHideTimer);
			shareProgressHideTimer = null;
		}
		shareProgressVisible = false;
		shareProgressAwaitingAck = false;
	}

	// When something was skipped or failed, wait for OK and put focus on it so
	// the message cannot disappear before it is read. The refresh keeps going
	// behind the dialog; only the auto-hide waits for nothing.
	$effect(() => {
		if (!shareProgressVisible || !shareProgressAwaitingAck) return;
		void tick().then(() => {
			shareDialogElement?.querySelector<HTMLButtonElement>('button')?.focus();
		});
	});

	function updateShareProgress(title: string, message: string, value: number, detail = '') {
		shareProgressTitle = title;
		shareProgressMessage = message;
		shareProgressValue = value;
		shareProgressDetail = detail;
	}

	function scheduleShareProgressHide() {
		if (shareProgressHideTimer) clearTimeout(shareProgressHideTimer);
		shareProgressHideTimer = setTimeout(() => {
			shareProgressVisible = false;
			shareProgressHideTimer = null;
		}, 900);
	}

	function showMobileSyncProgress(label: string, value: number, detail = '', tone: ProgressTone = 'normal') {
		if (mobileSyncProgressHideTimer) {
			clearTimeout(mobileSyncProgressHideTimer);
			mobileSyncProgressHideTimer = null;
		}
		mobileSyncProgressVisible = true;
		updateMobileSyncProgress(label, value, detail, tone);
	}

	function updateMobileSyncProgress(label: string, value: number, detail = '', tone: ProgressTone = 'normal') {
		mobileSyncProgressLabel = label;
		mobileSyncProgressValue = value;
		mobileSyncProgressDetail = detail;
		mobileSyncProgressTone = tone;
	}

	function scheduleMobileSyncProgressHide() {
		if (mobileSyncProgressHideTimer) clearTimeout(mobileSyncProgressHideTimer);
		mobileSyncProgressHideTimer = setTimeout(() => {
			mobileSyncProgressVisible = false;
			mobileSyncProgressHideTimer = null;
		}, 1800);
	}

	async function getConfiguredSyncEndpoint() {
		try {
			const settings = await TauriService.getSettings();
			if (settings.server_url_primary) {
				return { role: 'local', url: settings.server_url_primary };
			}
			if (settings.server_url_fallback) {
				return { role: 'vpn', url: settings.server_url_fallback };
			}
		} catch (e) {
			console.error('Failed to read sync settings:', e);
		}

		return { role: null, url: null };
	}

	function withTimeout<T>(promise: Promise<T>, timeoutMs: number, timeoutMessage: string) {
		let timeoutId: ReturnType<typeof setTimeout> | undefined;
		const timeout = new Promise<T>((_, reject) => {
			timeoutId = setTimeout(() => reject(new Error(timeoutMessage)), timeoutMs);
		});

		return Promise.race([promise.finally(() => clearTimeout(timeoutId)), timeout]);
	}

	function runShortcut(action: ShortcutAction) {
		const entry = selectedEntry();
		switch (action.type) {
			case 'quick-paste':
				void pasteEntryAt(action.index);
				return;
			case 'move':
				moveSelection(action.delta);
				return;
			case 'select-edge':
				selectEdge(action.edge);
				return;
			case 'focus-filter':
				filterBar?.focus();
				return;
		}

		if (!entry) return;
		switch (action.type) {
			case 'paste-plaintext':
				void pasteEntryPlaintext(entry.id);
				return;
			case 'toggle-star':
				void toggleStar(entry.id);
				return;
			case 'delete':
				void deleteEntry(entry.id);
				return;
			case 'preview':
				previewEntryId = entry.id;
				return;
		}
	}

	function handleGlobalKeydown(e: KeyboardEvent) {
		// Skip keyboard shortcuts on mobile
		if ($isMobile) return;
		if (e.isComposing) return;

		const target = e.target instanceof HTMLElement ? e.target : null;
		const textEditing = isTextEditingTarget(target);
		const activationControl = isInteractiveControl(target);
		const arrowControl = isArrowKeyControl(target);

		// Escape hides the popup
		if (e.key === 'Escape') {
			e.preventDefault();
			if (previewEntryId) {
				previewEntryId = null;
				return;
			}
			if (showSettings) {
				showSettings = false;
				return;
			}
			if (showShortcuts) {
				showShortcuts = false;
				return;
			}
			windowManager.close();
			return;
		}

		// Cmd+, opens settings
		if (e.key === ',' && (e.metaKey || e.ctrlKey)) {
			e.preventDefault();
			showSettings = true;
			return;
		}

		// ? opens the shortcut reference from the list, not while typing.
		if (
			e.key === '?' &&
			!e.metaKey &&
			!e.ctrlKey &&
			!e.altKey &&
			!showSettings &&
			!previewEntryId &&
			!showShortcuts &&
			!textEditing
		) {
			e.preventDefault();
			showShortcuts = true;
			return;
		}

		// The digits only mean something where the list shortcuts apply.
		if (
			isModKey(e.key, $platform) &&
			!showSettings &&
			!previewEntryId &&
			!showShortcuts
		) {
			quickKeysVisible = true;
		}

		let shortcut =
			e.defaultPrevented || showSettings || previewEntryId || showShortcuts
				? null
				: resolveShortcut(e, {
						platform: $platform,
						inTextField: textEditing,
						filterEmpty: !$filterText
					});
		// Enter variants belong to a focused button, link, menu item or field.
		if (shortcut?.type === 'paste-plaintext' && activationControl) shortcut = null;
		// Arrows, Home/End and Page keys belong to controls that use them.
		if (
			shortcut &&
			(shortcut.type === 'move' || shortcut.type === 'select-edge') &&
			arrowControl
		) {
			shortcut = null;
		}
		if (shortcut) {
			e.preventDefault();
			runShortcut(shortcut);
			return;
		}

		// Text fields keep typing, arrows and Enter; their Mod shortcuts already ran.
		if (textEditing) return;

		if (isTypeToFilterKey(e)) {
			e.preventDefault();
			filterBar?.typeToFilter(e.key);
			return;
		}

		if (arrowControl) return;

		if (e.key === 'ArrowDown') {
			e.preventDefault();
			moveSelection(1);
			return;
		}

		if (e.key === 'ArrowUp') {
			e.preventDefault();
			moveSelection(-1);
			return;
		}

		if (e.key === 'Enter') {
			if (activationControl) return;
			e.preventDefault();
			if (!e.repeat) pasteSelectedEntry();
		}
	}

</script>

<svelte:window
	onkeydown={handleGlobalKeydown}
	onkeyup={(e) => {
		if (isModKey(e.key, $platform)) quickKeysVisible = false;
	}}
	onblur={() => (quickKeysVisible = false)}
/>

<div
	class="window-frame s7-root"
	class:window-unfocused={!$windowFocused}
	class:mobile={$isMobile}
	class:android={$platform === 'android'}
>
	{#if !$isMobile}
		<TitleBar
			title="Copywraith"
			focused={$windowFocused}
			closable
			shadeable
			draggable
			onclose={handleWindowClose}
			onshade={handleWindowShade}
			ondragstart={handleWindowDrag}
		/>
	{/if}

	{#if $isMobile}
		<!--
			The OS draws the status bar icons over this strip. The Android plugin
			forces those icons dark because the strip is always paper white; the
			title bar below gives the phone the same System 7 window header as the
			desktop popup, without window controls a phone app cannot use.
		-->
		<header class="mobile-header">
			<div class="mobile-safe-top" aria-hidden="true"></div>
			<TitleBar title="Copywraith" />
		</header>
	{/if}

	{#if !isWindowShaded}
		<Notification notifications={$notifications} />

		{#if errorMessage}
			<ErrorBanner message={errorMessage} onclose={() => (errorMessage = '')} />
		{/if}

		<main class="app-content">
			<FilterBar bind:this={filterBar} onsettings={handleSettingsOpen} />
			<EntryList {quickKeysVisible} onpreview={(entry) => { previewEntryId = entry.id; }} />
			<UndoDeleteBar />
			<StatusBar
				progressVisible={mobileSyncProgressVisible}
				progressValue={mobileSyncProgressValue}
				progressTone={mobileSyncProgressTone}
				onshortcuts={() => (showShortcuts = true)}
				progressLabel={mobileSyncProgressLabel}
				bind:syncDetailsOpen
			/>
		</main>
	{/if}

	{#if !$isMobile && !isWindowShaded}
		<button
			type="button"
			class="resize-handle resize-handle-n"
			onmousedown={() => handleWindowResize('North')}
			aria-label="Resize north"
		></button>
		<button
			type="button"
			class="resize-handle resize-handle-e"
			onmousedown={() => handleWindowResize('East')}
			aria-label="Resize east"
		></button>
		<button
			type="button"
			class="resize-handle resize-handle-s"
			onmousedown={() => handleWindowResize('South')}
			aria-label="Resize south"
		></button>
		<button
			type="button"
			class="resize-handle resize-handle-w"
			onmousedown={() => handleWindowResize('West')}
			aria-label="Resize west"
		></button>
		<button
			type="button"
			class="resize-handle resize-handle-ne"
			onmousedown={() => handleWindowResize('NorthEast')}
			aria-label="Resize north east"
		></button>
		<button
			type="button"
			class="resize-handle resize-handle-se"
			onmousedown={() => handleWindowResize('SouthEast')}
			aria-label="Resize south east"
		></button>
		<button
			type="button"
			class="resize-handle resize-handle-sw"
			onmousedown={() => handleWindowResize('SouthWest')}
			aria-label="Resize south west"
		></button>
		<button
			type="button"
			class="resize-handle resize-handle-nw"
			onmousedown={() => handleWindowResize('NorthWest')}
			aria-label="Resize north west"
		></button>
	{/if}
</div>

<!--
	Dialogs sit outside the window frame so they can overlay it. On mobile the
	layer carries s7-root so they get the same System 7 typography as the list;
	desktop keeps its existing dialog styling.
-->
<div class="dialog-layer" class:s7-root={$isMobile} class:mobile={$isMobile}>
	{#if showSettings}
		<SettingsDialog bind:this={settingsDialog} onclose={() => (showSettings = false)} />
	{/if}

	{#if previewEntry}
		<EntryPreview entry={previewEntry} onclose={() => { previewEntryId = null; }} />
	{/if}

	{#if showShortcuts}
		<ShortcutsDialog onclose={() => (showShortcuts = false)} />
	{/if}

	{#if shareProgressVisible && $isMobile}
		<!-- The frame adds a 32px border on each side (content-box sizing). -->
		<ModalDialog width="min(340px, calc(100% - 64px))">
			<div class="mobile-progress-dialog" bind:this={shareDialogElement}>
				<div class="progress-title">{shareProgressTitle}</div>
				<ProgressBar
					value={shareProgressValue}
					max={100}
					height={16}
					ariaLabel={shareProgressTitle}
				/>
				<div class="progress-message" role="status" aria-live="polite">{shareProgressMessage}</div>
				{#if shareProgressDetail}
					<div class="progress-detail">{shareProgressDetail}</div>
				{/if}
				{#if shareProgressAwaitingAck}
					<div class="progress-actions">
						<Button variant="primary" onclick={closeShareProgress}>OK</Button>
					</div>
				{/if}
			</div>
		</ModalDialog>
	{/if}
</div>

<style>
	.window-frame {
		position: relative;
		display: flex;
		flex-direction: column;
		height: 100vh;
		height: 100dvh;
		border: 2px solid #000;
		box-sizing: border-box;
		background: #fff;
		overflow: hidden;
	}

	.window-unfocused {
		border-color: #999;
	}

	.app-content {
		display: flex;
		flex-direction: column;
		flex: 1;
		overflow: hidden;
	}

	/*
	 * Mobile: no window border, full screen. The status bar (StatusBar.svelte)
	 * pads itself by --safe-area-bottom so its grey runs under the gesture bar.
	 * Side insets keep landscape content clear of a display cutout.
	 */
	.window-frame.mobile {
		--safe-area-top: env(safe-area-inset-top, 0px);
		--safe-area-bottom: env(safe-area-inset-bottom, 0px);
		border: none;
		padding-left: env(safe-area-inset-left, 0px);
		padding-right: env(safe-area-inset-right, 0px);
	}

	.window-frame.mobile.android {
		--safe-area-top: max(env(safe-area-inset-top, 0px), 24px);
	}

	/* Only a styling scope: the dialogs position themselves. */
	.dialog-layer {
		display: contents;
	}

	/* Mobile dialogs scroll by touch too, so they use the list's thin thumb. */
	.dialog-layer.mobile :global(::-webkit-scrollbar) {
		width: 6px;
	}

	.dialog-layer.mobile :global(::-webkit-scrollbar-track) {
		background: var(--system7-color-paper, #fff);
		border-left: 1px solid var(--system7-color-ink, #000);
	}

	.dialog-layer.mobile :global(::-webkit-scrollbar-thumb) {
		background: var(--system7-color-scrollbar-thumb, #ccccff);
		background-image: none;
		border: 1px solid var(--system7-color-ink, #000);
		box-shadow: none;
	}

	/* Rows and buttons show their own System 7 press state; Android's blue
	   tap flash would sit on top of it. The property is inherited. */
	.window-frame.mobile,
	.dialog-layer.mobile {
		-webkit-tap-highlight-color: transparent;
	}

	/*
	 * The library stacks toasts 20px above the bottom safe area, which on a
	 * phone covers the status bar and its Sync button. Raise the stack by the
	 * bar's height as well; the library adds the safe-area inset itself.
	 */
	.window-frame.mobile {
		--system7-notification-offset-bottom: 64px;
	}

	.mobile-header {
		flex-shrink: 0;
		background: var(--system7-color-paper, #fff);
	}

	.mobile-safe-top {
		height: var(--safe-area-top);
	}

	/* Mobile-only, and inside s7-root there, so every text element needs its
	   own size: Geneva below 16px is illegible on a phone. */
	.mobile-progress-dialog {
		display: flex;
		flex-direction: column;
		gap: 10px;
		padding: 8px 4px;
		font-size: 16px;
	}

	.progress-title {
		font-size: 16px;
		font-weight: bold;
		text-align: center;
	}

	.progress-message {
		font-size: 16px;
		line-height: 1.35;
		text-align: center;
	}

	.progress-detail {
		/* Room for two long file names, with a cap for very long lists. */
		max-height: 160px;
		overflow: auto;
		font-size: 16px;
		line-height: 1.3;
		color: #555;
		word-break: break-word;
		border-top: 1px solid #bbb;
		padding-top: 6px;
	}

	.progress-actions {
		display: flex;
		justify-content: center;
		padding-top: 2px;
	}

	.progress-actions :global(.sys7-btn) {
		min-width: 88px;
		min-height: 44px;
		font-size: 16px;
	}

	.resize-handle {
		position: absolute;
		z-index: 20;
		padding: 0;
		border: 0;
		background: transparent;
	}

	.resize-handle-n,
	.resize-handle-s {
		left: 14px;
		right: 14px;
		height: 6px;
		cursor: ns-resize;
	}

	.resize-handle-e,
	.resize-handle-w {
		top: 39px;
		bottom: 14px;
		width: 6px;
		cursor: ew-resize;
	}

	.resize-handle-n {
		top: -1px;
	}

	.resize-handle-e {
		right: -1px;
	}

	.resize-handle-s {
		bottom: -1px;
	}

	.resize-handle-w {
		left: -1px;
	}

	.resize-handle-ne,
	.resize-handle-se,
	.resize-handle-sw,
	.resize-handle-nw {
		width: 14px;
		height: 14px;
	}

	.resize-handle-ne,
	.resize-handle-sw {
		cursor: nesw-resize;
	}

	.resize-handle-se,
	.resize-handle-nw {
		cursor: nwse-resize;
	}

	.resize-handle-ne {
		top: -1px;
		right: -1px;
	}

	.resize-handle-se {
		right: -1px;
		bottom: -1px;
	}

	.resize-handle-sw {
		bottom: -1px;
		left: -1px;
	}

	.resize-handle-nw {
		top: -1px;
		left: -1px;
	}
</style>
