<script lang="ts">
	import { onMount } from 'svelte';
	import { Button, ConfirmDialog, MovableDialog } from '@lkmc/system7-ui';
	import { TauriService } from '#lib/tauri.ts';
	import type { DeletedEntry } from '#lib/types.ts';
	import { isMobile } from '#lib/util/platform.ts';
	import { notify } from '#lib/util/notifications.ts';
	import { loadEntries, selectEntryIfLoaded } from '#lib/util/clipboardStore.ts';
	import { now, formatRelativeTime, RelativeTimeStyle } from '#lib/util/clock.ts';

	let { onclose }: { onclose: () => void } = $props();

	type ConfirmAction = { kind: 'entry'; id: string } | { kind: 'empty' };

	let entries: DeletedEntry[] = $state([]);
	let loading = $state(true);
	let loadError = $state('');
	let restoringId: string | null = $state(null);
	let deletingId: string | null = $state(null);
	let emptying = $state(false);
	let confirmAction: ConfirmAction | null = $state(null);

	let busy = $derived(restoringId !== null || deletingId !== null || emptying);
	let confirmMessage = $derived.by(() => {
		if (!confirmAction) return '';
		if (confirmAction.kind === 'empty') {
			const count = entries.length;
			return `Permanently delete the ${count} clip${count === 1 ? '' : 's'} shown here? This cannot be undone.`;
		}
		return 'Delete this clip permanently? This cannot be undone.';
	});
	let confirmOkText = $derived.by(() => {
		const action = confirmAction;
		return action && action.kind === 'empty' ? 'Delete Shown' : 'Delete Now';
	});

	onMount(() => {
		void loadGraveyard();
	});

	async function loadGraveyard() {
		loading = true;
		loadError = '';
		try {
			entries = await TauriService.getDeletedEntries();
		} catch (e) {
			console.error('Failed to load graveyard:', e);
			loadError = 'The graveyard could not be read.';
		} finally {
			loading = false;
		}
	}

	async function handleRestore(id: string) {
		if (busy) return;
		restoringId = id;
		try {
			const restored = await TauriService.restoreEntry(id);
			if (!restored) {
				notify('error', 'That clip is no longer in the graveyard');
				await loadGraveyard();
				return;
			}
			await loadGraveyard();
			await loadEntries();
			selectEntryIfLoaded(id);
			notify('success', 'Clip restored');
		} catch (e) {
			console.error('Failed to restore entry:', e);
			notify('error', 'Failed to restore clip');
		} finally {
			restoringId = null;
		}
	}

	async function handleConfirm() {
		const action = confirmAction;
		confirmAction = null;
		if (!action || busy) return;
		if (action.kind === 'empty') {
			await deleteAll();
		} else {
			await deleteOne(action.id);
		}
	}

	async function deleteOne(id: string) {
		deletingId = id;
		try {
			const deleted = await TauriService.deleteEntryPermanently(id);
			if (!deleted) {
				notify('error', 'That clip is no longer in the graveyard');
				await loadGraveyard();
				return;
			}
			await loadGraveyard();
			notify('success', 'Clip deleted permanently');
		} catch (e) {
			console.error('Failed to delete entry permanently:', e);
			notify('error', 'Failed to delete clip permanently');
		} finally {
			deletingId = null;
		}
	}

	async function deleteAll() {
		emptying = true;
		try {
			const count = await TauriService.emptyGraveyard(entries);
			await loadGraveyard();
			notify(
				'success',
				count === 0
					? 'These clips are no longer in the graveyard'
					: `Deleted ${count} clip${count === 1 ? '' : 's'} permanently`
			);
		} catch (e) {
			console.error('Failed to empty graveyard:', e);
			notify('error', 'Failed to empty the graveyard');
		} finally {
			emptying = false;
		}
	}

	function typeLabel(type: string): string {
		switch (type) {
			case 'text':
				return 'Text';
			case 'html':
				return 'HTML';
			case 'rtf':
				return 'RTF';
			case 'image':
				return 'Image';
			case 'file':
				return 'File';
			default:
				return type;
		}
	}

	function deletedWhen(value: string, nowMs: number): string {
		const timestamp = new Date(value).getTime();
		if (Number.isNaN(timestamp)) return 'Deleted';
		const relative = formatRelativeTime(value, nowMs, RelativeTimeStyle.Date);
		if (relative === 'now') return 'Deleted just now';
		// Within the 24 h graveyard window the Date style is always a short age.
		if (/^[0-9]+[mhd]$/.test(relative)) {
			return `Deleted ${relative} ago`;
		}
		return `Deleted ${new Date(timestamp).toLocaleString()}`;
	}
</script>

<MovableDialog title="Graveyard" {onclose} width={$isMobile ? '720px' : '420px'}>
	<div class="graveyard" class:mobile={$isMobile}>
		<p class="graveyard-note">
			Deleted clips stay on this device for 24 hours. Restore one to put it back, or delete it
			now to remove it for good.
			{#if entries.length === 100}Only the 100 most recent clips are shown.{/if}
		</p>

		{#if loading}
			<div class="graveyard-state" role="status">Loading the graveyard...</div>
		{:else if loadError}
			<div class="graveyard-state error" role="alert">{loadError}</div>
		{:else if entries.length === 0}
			<div class="graveyard-state">The graveyard is empty.</div>
		{:else}
			<ul class="graveyard-list">
				{#each entries as item (item.entry.id)}
					<li class="grave-row">
						<div class="grave-content">
							<div class="grave-preview">
								{#if item.entry.starred}
									<span class="grave-star" aria-label="Starred">★</span>
								{/if}
								{item.entry.preview}
							</div>
							<div class="grave-meta">
								{typeLabel(item.entry.content_type)} · {deletedWhen(item.deleted_at, $now)}
							</div>
						</div>
						<div class="grave-actions">
							<Button
								onclick={() => handleRestore(item.entry.id)}
								disabled={busy}
							>
								{restoringId === item.entry.id ? 'Restoring...' : 'Restore'}
							</Button>
							<Button
								onclick={() => (confirmAction = { kind: 'entry', id: item.entry.id })}
								disabled={busy}
							>
								{deletingId === item.entry.id ? 'Deleting...' : 'Delete now'}
							</Button>
						</div>
					</li>
				{/each}
			</ul>
		{/if}

		<div class="graveyard-actions">
			<Button
				onclick={() => (confirmAction = { kind: 'empty' })}
				disabled={busy || entries.length === 0}
			>
				{emptying ? 'Deleting...' : 'Delete Shown'}
			</Button>
			<Button onclick={onclose} disabled={busy}>Close</Button>
		</div>
	</div>
</MovableDialog>

{#if confirmAction}
	<ConfirmDialog
		message={confirmMessage}
		okText={confirmOkText}
		cancelText="Cancel"
		onconfirm={handleConfirm}
		oncancel={() => (confirmAction = null)}
	/>
{/if}

<style>
	.graveyard {
		display: flex;
		flex-direction: column;
		gap: 8px;
		font-size: 12px;
	}

	.graveyard-note {
		margin: 0;
		font-size: 11px;
		line-height: 1.35;
		color: #555;
	}

	.graveyard-state {
		padding: 16px 8px;
		text-align: center;
		color: #555;
		font-size: 12px;
	}

	.graveyard-state.error {
		color: #a01717;
	}

	.graveyard-list {
		list-style: none;
		margin: 0;
		padding: 0;
		max-height: 280px;
		overflow-y: auto;
		border: 1px solid #000;
		border-right-color: #fff;
		border-bottom-color: #fff;
		background: #fff;
	}

	.grave-row {
		display: flex;
		flex-direction: column;
		align-items: stretch;
		gap: 6px;
		padding: 6px 8px;
		border-bottom: 1px solid #ccc;
	}

	.grave-row:last-child {
		border-bottom: none;
	}

	.grave-content {
		min-width: 0;
	}

	.grave-preview {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: #555;
	}

	.grave-star {
		color: #000;
		margin-right: 4px;
	}

	.grave-meta {
		font-size: 10px;
		color: #777;
		margin-top: 2px;
	}

	.grave-actions {
		display: flex;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: 6px;
	}

	.graveyard-actions {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 6px;
		padding-top: 4px;
	}

	.graveyard.mobile {
		font-size: 16px;
	}

	.graveyard.mobile .graveyard-note {
		font-size: 16px;
		line-height: 20px;
	}

	.graveyard.mobile .graveyard-state {
		font-size: 16px;
	}

	.graveyard.mobile .grave-meta {
		font-size: 14px;
	}

	.graveyard.mobile .graveyard-list {
		max-height: 46vh;
	}

	.graveyard.mobile :global(.sys7-btn) {
		min-height: 44px;
	}
</style>
