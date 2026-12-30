<script lang="ts">
	import { Button, MovableDialog, ProgressBar } from '@lkmc/system7-ui';
	import { onMount } from 'svelte';
	import { TauriService } from '#lib/tauri.ts';
	import {
		entries,
		starredOnly,
		filterText,
		hasMoreEntries,
		loadError
	} from '#lib/util/clipboardStore.ts';
	import { isMobile, platform } from '#lib/util/platform.ts';
	import { setSyncEndpointStatus, syncEndpointStatus } from '#lib/util/syncStatusStore.ts';
	import { refusedPushLabel } from '#lib/util/syncRefused.ts';
	import { listCountLabel } from '#lib/util/listState.ts';
	import CapturePauseControl from './CapturePauseControl.svelte';

	let {
		progressVisible = false,
		progressValue = 0,
		progressTone = 'normal',
		progressLabel = '',
		syncDetailsOpen = $bindable(false),
		onshortcuts
	}: {
		progressVisible?: boolean;
		progressValue?: number;
		progressTone?: 'normal' | 'success' | 'error';
		progressLabel?: string;
		syncDetailsOpen?: boolean;
		onshortcuts?: () => void;
	} = $props();

	let countLabel = $derived(
		listCountLabel({
			count: $entries.length,
			hasMore: $hasMoreEntries,
			filter: $filterText,
			starredOnly: $starredOnly,
			error: $loadError
		})
	);
	let mod = $derived($platform === 'macos' ? '⌘' : 'Ctrl+');
	let shortcutHint = $derived(
		`Enter paste · ${$platform === 'macos' ? '⇧' : 'Shift+'}Enter plain · ${mod}1–9 quick paste · ${mod}S star`
	);
	let shortcutHelp = $derived(
		[
			'Click or Enter: paste',
			`${$platform === 'macos' ? 'Option' : 'Alt'}+click, Shift+Enter or ${$platform === 'macos' ? 'Option' : 'Alt'}+Enter: paste as plain text`,
			`${mod}1 to ${mod}9: paste that row`,
			`${mod}S: star or unstar`,
			`${mod}Y: preview`,
			`${mod}Backspace: delete (with an empty filter)`,
			`↑/↓, Page Up/Down: move · ${mod}F: filter`
		].join('\n')
	);
	let configuredLocalUrl: string | null = $state(null);
	let configuredVpnUrl: string | null = $state(null);
	let settingsError: string | null = $state(null);
	let isSyncing = $state(false);
	let lastSyncSummary: string | null = $state(null);
	let refusedTooLarge = $state(0);
	let refusedOther = $state(0);
	let refusedLabel = $derived(refusedPushLabel(refusedTooLarge, refusedOther));

	function formatEndpointHost(url: string | null): string {
		if (!url) return '';

		try {
			return new URL(url).host;
		} catch {
			return url.replace(/^https?:\/\//, '').replace(/\/$/, '');
		}
	}

	function formatRole(role: string | null): string {
		if (role === 'vpn') return 'VPN';
		if (!role) return 'server';
		return role.charAt(0).toUpperCase() + role.slice(1);
	}

	let endpointText = $derived.by(() => {
		const status = $syncEndpointStatus;

		if (status.state === 'checking') return 'Sync: checking...';
		if (status.state === 'disabled') return 'Sync: off';
		if (status.state === 'unreachable') return 'Sync: unreachable';
		if (status.state === 'unauthorized') return 'Sync: password rejected';
		if (status.state === 'error') return 'Sync: server error';

		const host = formatEndpointHost(status.url);
		const role = formatRole(status.role);
		return host ? `Sync: ${role} (${host})` : `Sync: ${role}`;
	});

	let endpointTooltip = $derived.by(() => {
		const status = $syncEndpointStatus;
		if (status.state === 'online' && status.url) {
			return `${formatRole(status.role)} endpoint: ${status.url}`;
		}

		if (status.state === 'disabled') {
			return 'Sync is disabled (no server URL configured)';
		}

		if (status.state === 'unreachable') {
			return 'Configured servers are unreachable';
		}

		if (status.state === 'unauthorized') {
			return 'The server rejected the password in Settings';
		}

		if (status.state === 'error') {
			return 'The server answered with an error';
		}

		return 'Checking sync endpoint';
	});

	let checkedAtText = $derived.by(() => {
		const checkedAt = $syncEndpointStatus.checked_at;
		if (!checkedAt) return 'Not reported yet';

		const date = new Date(checkedAt);
		if (Number.isNaN(date.getTime())) return checkedAt;
		return date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
	});

	let configuredEndpointUrl = $derived(configuredLocalUrl ?? configuredVpnUrl);
	let endpointUrlText = $derived(
		$syncEndpointStatus.url ?? configuredEndpointUrl ?? 'No server URL configured'
	);
	let endpointRoleText = $derived(formatRole($syncEndpointStatus.role));
	let syncMessage = $derived($syncEndpointStatus.message ?? endpointTooltip);
	let localUrlText = $derived(configuredLocalUrl ?? 'Not configured');
	let vpnUrlText = $derived(configuredVpnUrl ?? 'Not configured');

	onMount(() => {
		void loadSyncSettings();
		void loadRefusedPushCounts();
	});

	async function loadRefusedPushCounts() {
		try {
			const counts = await TauriService.getRefusedPushCounts();
			refusedTooLarge = counts?.too_large ?? 0;
			refusedOther = counts?.refused ?? 0;
		} catch {
			refusedTooLarge = 0;
			refusedOther = 0;
		}
	}

	/**
	 * Opening the details panel is a read-only action.
	 *
	 * It used to call syncNow(), so simply looking at why sync was slow started
	 * another full push-and-pull — the most expensive operation in the app.
	 * Syncing is now only ever triggered by the explicit button below.
	 */
	function toggleSyncDetails(event: MouseEvent) {
		event.stopPropagation();
		syncDetailsOpen = !syncDetailsOpen;
		if (syncDetailsOpen) {
			void loadSyncSettings();
			void loadRefusedPushCounts();
		}
	}

	async function loadSyncSettings() {
		try {
			const settings = await TauriService.getSettings();
			configuredLocalUrl = settings.server_url_primary?.trim() || null;
			configuredVpnUrl = settings.server_url_fallback?.trim() || null;
			settingsError = null;
		} catch (e) {
			settingsError = String(e);
		}
	}

	async function handleSyncNow() {
		if (isSyncing) return;
		isSyncing = true;
		lastSyncSummary = null;

		const role = configuredLocalUrl ? 'local' : configuredVpnUrl ? 'vpn' : null;
		const url = configuredLocalUrl ?? configuredVpnUrl;

		setSyncEndpointStatus({
			state: 'checking',
			role,
			url,
			message: 'Sync started from the status bar.'
		});

		try {
			const result = await TauriService.syncNow();
			setSyncEndpointStatus(result.endpoint_status);

			// Backend timeouts resolve normally; only online results indicate success.
			if (result.endpoint_status.state !== 'online') {
				lastSyncSummary =
					result.endpoint_status.state === 'disabled'
						? 'Sync is disabled. Configure a server in Settings.'
						: result.endpoint_status.state === 'unauthorized'
							? 'The server rejected the password. Update it in Settings.'
							: result.endpoint_status.state === 'error'
								? 'The server answered with an error. See the message above.'
								: 'Sync did not complete. See the message above.';
				return;
			}

			lastSyncSummary =
				result.pulled > 0
					? `Pulled ${result.pulled} entr${result.pulled === 1 ? 'y' : 'ies'}.`
					: 'No new entries pulled.';
		} catch (e) {
			setSyncEndpointStatus({
				state: 'unreachable',
				role,
				url,
				message: String(e)
			});
			lastSyncSummary = 'Sync failed. See the message below.';
		} finally {
			isSyncing = false;
			void loadRefusedPushCounts();
		}
	}
</script>

<div class="status-bar" class:mobile={$isMobile}>
	{#if $isMobile && progressVisible}
		<!--
			A phone has no room in the status row for the stage name, so the
			current stage and percent sit in their own strip above it. The live
			region tells TalkBack what the bar is doing, not just its value.
		-->
		<div
			class="mobile-progress-strip"
			class:success={progressTone === 'success'}
			class:error={progressTone === 'error'}
			role="status"
			aria-live="polite"
		>
			<div class="mobile-progress-heading">
				<span class="mobile-progress-label">{progressLabel || 'Updating clipboard history...'}</span>
				<span class="mobile-progress-percent" aria-hidden="true">{Math.round(progressValue)}%</span>
			</div>
			<ProgressBar
				value={progressValue}
				max={100}
				height={8}
				ariaLabel={progressLabel || 'Mobile sync progress'}
			/>
		</div>
	{/if}
	<div class="status-row">
		<span class="status-text" aria-live="polite">
			{countLabel}
		</span>
		<span class="status-hint" title={$isMobile ? undefined : shortcutHelp}>
			{#if $isMobile}
				Tap to copy
			{:else}
				{shortcutHint}
			{/if}
		</span>
		<div class="sync-status-wrap">
			{#if !$isMobile}
				<button
					type="button"
					class="status-help"
					title="Keyboard shortcuts (?)"
					aria-label="Keyboard shortcuts"
					onclick={onshortcuts}
				>
					?
				</button>
				<CapturePauseControl />
			{/if}
			<button
				type="button"
				class="status-endpoint"
				class:online={$syncEndpointStatus.state === 'online'}
				class:disabled={$syncEndpointStatus.state === 'disabled'}
				class:unreachable={$syncEndpointStatus.state === 'unreachable' ||
					$syncEndpointStatus.state === 'error'}
				class:unauthorized={$syncEndpointStatus.state === 'unauthorized'}
				class:checking={$syncEndpointStatus.state === 'checking'}
				title={endpointTooltip}
				aria-expanded={syncDetailsOpen}
				onclick={toggleSyncDetails}
			>
				{endpointText}
			</button>

		</div>
	</div>
</div>

{#if syncDetailsOpen}
	<MovableDialog title="Sync Details" width="360px" onclose={() => (syncDetailsOpen = false)}>
		<div class="sync-details-body" class:mobile={$isMobile} role="status">
			{#if refusedLabel}
				<p class="sync-refused">{refusedLabel}. Sync Now tries them again.</p>
			{/if}
			<div class="sync-details-row">
				<span>State</span>
				<strong>{endpointText}</strong>
			</div>
			<div class="sync-details-row">
				<span>Endpoint</span>
				<strong>{endpointRoleText}</strong>
			</div>
			<div class="sync-details-row">
				<span>URL</span>
				<strong>{endpointUrlText}</strong>
			</div>
			<div class="sync-details-row">
				<span>Local URL</span>
				<strong>{localUrlText}</strong>
			</div>
			<div class="sync-details-row">
				<span>VPN URL</span>
				<strong>{vpnUrlText}</strong>
			</div>
			<div class="sync-details-row">
				<span>Updated</span>
				<strong>{checkedAtText}</strong>
			</div>
			<p>{syncMessage}</p>
			{#if settingsError}
				<p>Settings read failed: {settingsError}</p>
			{/if}
		</div>
		<div class="sync-details-actions" class:mobile={$isMobile}>
			{#if lastSyncSummary}
				<span class="sync-summary" role="status">{lastSyncSummary}</span>
			{/if}
			<Button onclick={handleSyncNow} disabled={isSyncing}>
				{isSyncing ? 'Syncing...' : 'Sync Now'}
			</Button>
		</div>
	</MovableDialog>
{/if}

<style>
	.status-bar {
		position: relative;
		display: flex;
		flex-direction: column;
		border-top: 1px solid #000;
		background: #eee;
		font-size: 13px;
		user-select: none;
		flex-shrink: 0;
	}

	.status-row {
		display: grid;
		grid-template-columns: auto minmax(48px, 1fr) auto;
		align-items: center;
		gap: 8px;
		padding: 4px 8px;
	}

	.status-text {
		font-weight: bold;
		white-space: nowrap;
	}

	.sync-status-wrap {
		position: relative;
		display: flex;
		align-items: center;
		gap: 6px;
		justify-self: end;
		min-width: 0;
	}

	.status-help {
		padding: 2px 6px;
		border: 1px solid #777;
		background: #f5f5f5;
		color: inherit;
		font: inherit;
		font-size: 13px;
		white-space: nowrap;
		cursor: pointer;
	}

	.status-endpoint {
		max-width: min(280px, 42vw);
		padding: 2px 6px;
		border: 1px solid #777;
		background: #f5f5f5;
		color: inherit;
		font: inherit;
		font-size: 13px;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
		cursor: pointer;
	}

	.status-endpoint.online {
		border-color: #2f6d35;
		background: #e7f4e7;
	}

	.status-endpoint.disabled {
		opacity: 0.8;
	}

	.status-endpoint.unreachable {
		border-color: #b35a00;
		background: #fff3e6;
	}

	.status-endpoint.unauthorized {
		border-color: #a01717;
		background: #fdeaea;
		font-weight: bold;
	}

	.status-endpoint.checking {
		border-style: dotted;
	}

	.sync-details-body {
		display: flex;
		flex-direction: column;
		gap: 6px;
		font-size: 12px;
		max-height: calc(100vh - 170px);
		overflow-y: auto;
	}

	.sync-details-row {
		display: grid;
		grid-template-columns: 76px minmax(0, 1fr);
		gap: 8px;
	}

	.sync-details-row span {
		color: #555;
	}

	.sync-details-row strong {
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.sync-details-body p {
		margin: 8px 0;
		line-height: 1.35;
	}

	.sync-details-body .sync-refused {
		margin: 0 0 4px;
		font-weight: bold;
	}

	.sync-details-actions {
		display: flex;
		align-items: center;
		justify-content: flex-end;
		gap: 8px;
		margin-top: 4px;
		padding-top: 8px;
		border-top: 1px solid #ccc;
	}

	.sync-summary {
		flex: 1;
		min-width: 0;
		font-size: 11px;
		color: #555;
		overflow-wrap: anywhere;
	}

	.status-hint {
		justify-self: end;
		opacity: 0.6;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
		min-width: 0;
	}

	.mobile-progress-strip {
		display: flex;
		flex-direction: column;
		gap: 4px;
		padding: 6px 8px 5px;
		border-bottom: 1px solid #000;
	}

	.mobile-progress-heading {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 8px;
		font-size: 16px;
		line-height: 20px;
	}

	.mobile-progress-label {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: bold;
	}

	.mobile-progress-percent {
		flex-shrink: 0;
		font-variant-numeric: tabular-nums;
	}

	.mobile-progress-strip.success .mobile-progress-label {
		color: #1d5c24;
	}

	.mobile-progress-strip.error .mobile-progress-label {
		color: #a01717;
	}

	/*
	 * Mobile: the bar also fills the bottom safe area so its grey runs under
	 * the gesture bar instead of leaving a white strip. Text is sized per
	 * element because the library gives unsized elements 24px; 16px is
	 * Geneva's crisp 1x size.
	 */
	/*
	 * The middle track keeps room for the sync progress bar, and the endpoint
	 * button shrinks to its own track (ellipsizing) instead of painting over it.
	 */
	.status-bar.mobile .status-row {
		grid-template-columns: auto minmax(64px, 1fr) auto;
		padding-bottom: calc(4px + var(--safe-area-bottom, 0px));
	}

	.status-bar.mobile .sync-status-wrap {
		max-width: 100%;
	}

	.status-bar.mobile .status-text,
	.status-bar.mobile .status-hint {
		font-size: 16px;
	}

	.status-bar.mobile .status-endpoint {
		max-width: 60vw;
		min-height: 32px;
		padding: 4px 8px;
		font-size: 16px;
	}

	.sync-details-body.mobile span,
	.sync-details-body.mobile strong,
	.sync-details-body.mobile p {
		font-size: 16px;
	}

	.sync-details-actions.mobile .sync-summary {
		font-size: 16px;
	}

	.sync-details-actions.mobile :global(.sys7-btn) {
		min-height: 44px;
	}

	@media (max-width: 920px) {
		.status-hint {
			display: none;
		}

		.sync-status-wrap {
			justify-self: end;
		}
	}
</style>
