<script lang="ts">
	import { onMount } from 'svelte';
	import { Button, MovableDialog } from '@lkmc/system7-ui';
	import { TauriService } from '#lib/tauri.ts';
	import type { DeletedEntry } from '#lib/types.ts';
	import { isMobile } from '#lib/util/platform.ts';
	import { notify } from '#lib/util/notifications.ts';
	import { loadEntries } from '#lib/util/clipboardStore.ts';
	import { now, formatRelativeTime, RelativeTimeStyle } from '#lib/util/clock.ts';

	let { onclose }: { onclose: () => void } = $props();

	let entries: DeletedEntry[] = $state([]);
	let loading = $state(true);
	let loadError = $state('');
	let restoringId: string | null = $state(null);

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
		if (restoringId) return;
		restoringId = id;
		try {
			const restored = await TauriService.restoreEntry(id);
			if (!restored) {
				notify('error', 'That clip is no longer in the graveyard');
				await loadGraveyard();
				return;
			}
			entries = entries.filter((item) => item.entry.id !== id);
			await loadEntries();
			notify('success', 'Clip restored');
		} catch (e) {
			console.error('Failed to restore entry:', e);
			notify('error', 'Failed to restore clip');
		} finally {
			restoringId = null;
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
			Deleted clips rest here for 24 hours. Restore one to put it back in your history.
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
						<Button
							onclick={() => handleRestore(item.entry.id)}
							disabled={restoringId === item.entry.id}
						>
							{restoringId === item.entry.id ? 'Restoring...' : 'Restore'}
						</Button>
					</li>
				{/each}
			</ul>
		{/if}

		<div class="graveyard-actions">
			<Button onclick={onclose}>Close</Button>
		</div>
	</div>
</MovableDialog>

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
		max-height: 300px;
		overflow-y: auto;
		border: 1px solid #000;
		border-right-color: #fff;
		border-bottom-color: #fff;
		background: #fff;
	}

	.grave-row {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 6px 8px;
		border-bottom: 1px solid #ccc;
	}

	.grave-row:last-child {
		border-bottom: none;
	}

	.grave-content {
		flex: 1;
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

	.graveyard-actions {
		display: flex;
		justify-content: flex-end;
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
