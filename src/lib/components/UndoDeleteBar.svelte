<script lang="ts">
	import { Button } from '@lkmc/system7-ui';
	import { isMobile } from '#lib/util/platform.ts';
	import {
		recentlyDeleted,
		undoDelete,
		clearRecentlyDeleted
	} from '#lib/util/clipboardStore.ts';

	let restoring = $state(false);

	async function handleUndo() {
		if (restoring) return;
		restoring = true;
		try {
			await undoDelete();
		} finally {
			restoring = false;
		}
	}
</script>

{#if $recentlyDeleted}
	<div class="undo-bar" class:mobile={$isMobile} role="status">
		<span class="undo-text">
			Clip deleted:
			<span class="undo-preview">{$recentlyDeleted.preview}</span>
		</span>
		<div class="undo-actions">
			<Button onclick={handleUndo} disabled={restoring}>
				{restoring ? 'Restoring...' : 'Undo'}
			</Button>
			<button
				type="button"
				class="undo-dismiss"
				aria-label="Dismiss undo"
				onclick={clearRecentlyDeleted}
			>
				×
			</button>
		</div>
	</div>
{/if}

<style>
	.undo-bar {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 4px 8px;
		border-top: 1px solid #000;
		background: #ffffcc;
		font-size: 12px;
		flex-shrink: 0;
	}

	.undo-text {
		flex: 1;
		min-width: 0;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}

	.undo-preview {
		font-weight: bold;
	}

	.undo-actions {
		display: flex;
		align-items: center;
		gap: 6px;
		flex-shrink: 0;
	}

	.undo-dismiss {
		width: 20px;
		height: 20px;
		padding: 0;
		border: 1px solid #000;
		border-right-color: #666;
		border-bottom-color: #666;
		background: #fff;
		font-size: 14px;
		line-height: 1;
		cursor: pointer;
	}

	.undo-dismiss:active {
		border-right-color: #000;
		border-bottom-color: #000;
		border-left-color: #666;
		border-top-color: #666;
	}

	.undo-bar.mobile {
		padding: 6px 8px;
		font-size: 16px;
	}

	.undo-bar.mobile :global(.sys7-btn) {
		min-height: 44px;
	}

	.undo-bar.mobile .undo-dismiss {
		width: 44px;
		height: 44px;
		font-size: 22px;
	}
</style>
